//! OSM API 0.6 client (blocking; call it from worker threads).

use super::model::*;
use super::xml;
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use std::time::Duration;

/// Debug output never shows the token (see the `Debug` impl below).
#[derive(Clone, Default, Deserialize)]
pub struct Server {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub token: Option<String>,
    /// True for the real OpenStreetMap database. Uploads there need an
    /// extra confirmation in the app.
    #[serde(default)]
    pub live: bool,
    /// OAuth 2 client ID for "Sign in"; live OSM uses Brisk's own.
    #[serde(default)]
    pub client_id: Option<String>,
    /// Where the sign-in pages live, if not at `url`.
    #[serde(default)]
    pub auth_url: Option<String>,
    /// True when `token` came from signing in (the saved sign-ins), so it can be
    /// signed out; false for a token written into servers.json.
    #[serde(skip)]
    pub token_from_brisk: bool,
    /// Which backend (see `super::backend`) serves this server; none, or a
    /// kind no plugin knows, means a plain OSM API server.
    #[serde(default)]
    pub kind: Option<String>,
    /// Every other key of the server's entry in servers.json, for its
    /// backend to read.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("live", &self.live)
            .field("client_id", &self.client_id)
            .field("auth_url", &self.auth_url)
            .field("token_from_brisk", &self.token_from_brisk)
            .field("kind", &self.kind)
            .field("extra", &self.extra)
            .finish()
    }
}

impl Server {
    /// The backend for this server's kind, if it isn't a plain OSM server.
    pub fn backend(&self) -> Option<&'static dyn super::backend::ServerBackend> {
        super::backend::backend_for(self.kind.as_deref())
    }

    /// A plain OSM API server (notes, history and the like work on it).
    pub fn is_osm(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k.is_empty() || k == "osm")
    }

    /// Whether this server has `feature` (a plain OSM server has them all).
    pub fn supports(&self, feature: super::backend::Feature) -> bool {
        self.backend().is_none_or(|b| b.supports(self, feature))
    }

    /// OSM servers take uploads; others as their backend says. A server of
    /// a kind no plugin provides never does.
    pub fn can_upload(&self) -> bool {
        match self.backend() {
            Some(b) => b.can_upload(self),
            None => self.is_osm(),
        }
    }
}

#[derive(Deserialize)]
struct ServersFile {
    servers: Vec<Server>,
}

/// Reads ~/.config/brisk/servers.json, falling back to a local test server
/// plus read-only live OSM.
pub fn load_servers() -> Vec<Server> {
    let mut list = read_servers();
    // A server of a kind no plugin in this build provides can't be used:
    // leave it out rather than treat it as an OSM server.
    list.retain(|s| {
        let usable = s.is_osm() || s.backend().is_some();
        if !usable {
            eprintln!("servers.json: skipping {:?}: no support for kind {:?} in this build", s.name, s.kind.as_deref().unwrap_or(""));
        }
        usable
    });
    if list.is_empty() {
        list = default_servers();
    }
    // Demo mode: OSM servers only (nothing a plugin adds).
    if crate::demo::on() {
        list.retain(Server::is_osm);
        if list.is_empty() {
            list = default_servers();
        }
    } else {
        // Servers the plugins add to those in servers.json.
        let extra = super::backend::extra_servers(&list);
        list.extend(extra);
    }
    let saved = super::oauth::saved_tokens();
    for s in &mut list {
        if s.token.as_deref().is_none_or(str::is_empty) {
            if let Some(t) = saved.get(&s.url) {
                s.token = Some(t.clone());
                s.token_from_brisk = true;
            }
        }
    }
    list
}

fn read_servers() -> Vec<Server> {
    let path = crate::config_file("servers.json");
    if let Some(p) = path {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(f) = serde_json::from_str::<ServersFile>(&text) {
                if !f.servers.is_empty() {
                    return f.servers;
                }
            }
        }
    }
    default_servers()
}

fn default_servers() -> Vec<Server> {
    vec![
        Server { name: "Local test server".into(), url: "http://localhost:3000".into(), token: None, live: false, ..Default::default() },
        Server { name: "OpenStreetMap (live)".into(), url: "https://api.openstreetmap.org".into(), token: None, live: true, ..Default::default() },
    ]
}

pub const USER_AGENT: &str = concat!("brisk/", env!("CARGO_PKG_VERSION"));

#[derive(Clone)]
pub struct Api {
    pub server: Server,
    agent: ureq::Agent,
    /// Set for a server with a plugin backend; reads and sign-in checks go
    /// there instead of the OSM API.
    pub backend: Option<std::sync::Arc<dyn super::backend::Connection>>,
}

impl Api {
    pub fn new(server: Server) -> Self {
        let agent = crate::http::agent_connect(Duration::from_secs(15), Duration::from_secs(300));
        let backend = server.backend().map(|b| b.connect(&server));
        Self { server, agent, backend }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/0.6/{}", self.server.url.trim_end_matches('/'), path)
    }

    fn auth(&self, req: ureq::Request) -> Result<ureq::Request> {
        match &self.server.token {
            Some(t) if !t.is_empty() => {
                crate::http::check_credentials_url(req.url())?;
                Ok(req.set("Authorization", &format!("Bearer {t}")))
            }
            _ => bail!("no API token configured for {}", self.server.name),
        }
    }

    fn read_body(resp: ureq::Response) -> Result<Vec<u8>> {
        Ok(crate::http::read_capped(resp, crate::http::MAX_DATA_BYTES)?)
    }

    fn check(r: std::result::Result<ureq::Response, ureq::Error>) -> Result<ureq::Response> {
        match r {
            Ok(resp) => Ok(resp),
            Err(ureq::Error::Status(code, resp)) => {
                let msg = resp.into_string().unwrap_or_default();
                Err(anyhow!("HTTP {code}: {}", msg.trim()))
            }
            Err(e) => Err(anyhow!(e)),
        }
    }

    /// Everything in a bbox (min_lon, min_lat, max_lon, max_lat).
    pub fn map(&self, bbox: (f64, f64, f64, f64)) -> Result<Graph> {
        if let Some(b) = &self.backend {
            return b.read_map(bbox);
        }
        let url = self.url(&format!("map?bbox={:.7},{:.7},{:.7},{:.7}", bbox.0, bbox.1, bbox.2, bbox.3));
        let resp = Self::check(self.agent.get(&url).call())?;
        let mut g = xml::parse_osm(&Self::read_body(resp)?)?;
        // openstreetmap-website's own (Rails) map call lists only the
        // relation members that matched the box; live OSM answers map calls
        // with cgimap, which sends whole relations. On test servers, fetch
        // the relations again in full so none is edited with members missing.
        if !self.server.live && !g.relations.is_empty() {
            let mut ids: Vec<Id> = g.relations.keys().copied().collect();
            ids.sort_unstable();
            for chunk in ids.chunks(100) {
                let list = chunk.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(",");
                let resp = Self::check(self.agent.get(&self.url(&format!("relations?relations={list}"))).call())?;
                g.relations.extend(xml::parse_osm(&Self::read_body(resp)?)?.relations);
            }
        }
        Ok(g)
    }

    /// One entity by type and id (ways and relations come back without their nodes).
    pub fn element(&self, kind: Kind, id: Id) -> Result<Graph> {
        self.osm_only()?;
        let resp = Self::check(self.agent.get(&self.url(&format!("{}/{id}", kind.as_str()))).call())?;
        xml::parse_osm(&Self::read_body(resp)?)
    }

    /// Every version of one entity, oldest first (OSM servers only).
    pub fn history(&self, kind: Kind, id: Id) -> Result<Vec<super::history::Entry>> {
        self.osm_only()?;
        let resp = Self::check(self.agent.get(&self.url(&format!("{}/{id}/history", kind.as_str()))).call())?;
        super::history::parse_history(&Self::read_body(resp)?)
    }

    /// The server's newest copy of each entity (`None` if deleted), plus the
    /// nodes of those ways, so a merge can use them.
    pub fn latest(&self, refs: &[ERef]) -> Result<(Vec<(ERef, Option<Entity>)>, Graph)> {
        self.osm_only()?;
        let mut out = Vec::new();
        let mut extra = Graph::default();
        for r in refs {
            let path = match r.kind {
                Kind::Way => format!("way/{}/full", r.id),
                k => format!("{}/{}", k.as_str(), r.id),
            };
            match self.agent.get(&self.url(&path)).call() {
                Ok(resp) => {
                    let g = xml::parse_osm(&Self::read_body(resp)?)?;
                    out.push((*r, g.get(*r)));
                    for n in g.nodes.into_values() {
                        extra.nodes.insert(n.id, n);
                    }
                }
                Err(ureq::Error::Status(410, _)) => out.push((*r, None)),
                Err(e) => return Err(Self::check(Err(e)).unwrap_err()),
            }
        }
        Ok((out, extra))
    }

    /// The OSM API calls only work on OSM servers.
    fn osm_only(&self) -> Result<()> {
        match &self.backend {
            Some(b) => bail!("{}", b.changeset_refusal()),
            None => Ok(()),
        }
    }

    pub fn create_changeset(&self, tags: &Tags) -> Result<i64> {
        self.osm_only()?;
        let req = self.auth(self.agent.put(&self.url("changeset/create")))?.set("Content-Type", "text/xml");
        let resp = Self::check(req.send_string(&xml::changeset_xml(tags)))?;
        let body = resp.into_string()?;
        body.trim().parse().map_err(|_| anyhow!("unexpected changeset id: {body}"))
    }

    pub fn upload(&self, changeset: i64, osmchange: &str) -> Result<Vec<xml::DiffRow>> {
        self.osm_only()?;
        let req = self
            .auth(self.agent.post(&self.url(&format!("changeset/{changeset}/upload"))))?
            .set("Content-Type", "text/xml");
        let resp = Self::check(req.send_string(osmchange))?;
        xml::parse_diff_result(&Self::read_body(resp)?)
    }

    pub fn close_changeset(&self, changeset: i64) -> Result<()> {
        let req = self.auth(self.agent.put(&self.url(&format!("changeset/{changeset}/close"))))?;
        Self::check(req.call())?;
        Ok(())
    }

    /// The signed-in user's display name (checks the token works).
    pub fn whoami(&self) -> Result<String> {
        if let Some(b) = &self.backend {
            return b.whoami();
        }
        let req = self.auth(self.agent.get(&self.url("user/details")))?;
        let body = Self::check(req.call())?.into_string()?;
        body.split("display_name=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("no display_name in user details"))
    }

    /// Creates a changeset, uploads one osmChange built for it, and closes it.
    pub fn upload_changes(
        &self,
        tags: &Tags,
        create: &[Entity],
        modify: &[Entity],
        delete: &[Entity],
    ) -> Result<(i64, Vec<xml::DiffRow>)> {
        let cs = self.create_changeset(tags)?;
        let osc = xml::write_osmchange(cs, create, modify, delete);
        let result = self.upload(cs, &osc);
        // Close even when the upload failed, so no changeset is left open.
        let closed = self.close_changeset(cs);
        let rows = result?;
        // The edits are on the server now: a failed close must not read as
        // a failed upload, or they would be sent again. The server closes
        // an idle changeset itself within the hour.
        if let Err(e) = closed {
            eprintln!("changeset {cs} uploaded but not closed: {e}");
        }
        Ok((cs, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn unknown_kind_is_not_osm_and_never_uploads() {
        let plain = Server { name: "a".into(), url: "http://localhost:3000".into(), ..Default::default() };
        assert!(plain.is_osm() && plain.can_upload());
        let osm = Server { kind: Some("osm".into()), ..plain.clone() };
        assert!(osm.is_osm() && osm.can_upload());
        // No plugin in the tests provides this kind.
        let other = Server { kind: Some("no-such-kind".into()), ..plain };
        assert!(!other.is_osm());
        assert!(other.backend().is_none());
        assert!(!other.can_upload());
    }

    type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// A one-shot local HTTP server: answers each request with the next
    /// canned (status, body), or drops the connection for status 0. The
    /// request lines it got ("PUT /api/0.6/...") are kept in order.
    fn serve_seen(answers: Vec<(u16, &'static str)>) -> (String, Seen) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen = Seen::default();
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for (code, body) in answers {
                let Ok((mut s, _)) = l.accept() else { return };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut len = 0;
                let mut first = true;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if first {
                        seen2.lock().unwrap().push(line.split(" HTTP/").next().unwrap_or("").to_string());
                        first = false;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut b = vec![0; len];
                let _ = std::io::Read::read_exact(&mut r, &mut b);
                if code == 0 {
                    continue; // drop the connection
                }
                let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        (url, seen)
    }

    fn serve(answers: Vec<(u16, &'static str)>) -> String {
        serve_seen(answers).0
    }

    fn api(url: String) -> Api {
        Api::new(Server { name: "test".into(), url, token: Some("t".into()), ..Default::default() })
    }

    #[test]
    fn errors_come_back_as_errors() {
        let a = api(serve(vec![(500, "boom"), (200, "<osm><node id="), (0, ""), (200, "not xml at all <")]));
        let bbox = (0.0, 0.0, 0.001, 0.001);
        assert!(a.map(bbox).unwrap_err().to_string().contains("HTTP 500: boom"));
        assert!(a.map(bbox).is_err(), "truncated XML");
        assert!(a.map(bbox).is_err(), "dropped connection");
        let _ = a.map(bbox); // garbage: an error or an empty graph, never a panic
    }

    #[test]
    fn server_down_is_an_error() {
        // A port that was free a moment ago.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let a = api(format!("http://127.0.0.1:{port}"));
        assert!(a.map((0.0, 0.0, 0.001, 0.001)).is_err());
        assert!(a.upload_changes(&Tags::new(), &[], &[], &[]).is_err());
    }

    #[test]
    fn latest_maps_410_to_deleted() {
        let a = api(serve(vec![(410, ""), (404, "nope")]));
        let (got, _) = a.latest(&[ERef::node(5)]).unwrap();
        assert_eq!(got, vec![(ERef::node(5), None)]);
        assert!(a.latest(&[ERef::node(6)]).is_err());
    }

    #[test]
    fn failed_upload_still_closes_the_changeset() {
        // create → 42, upload → 409, close → 200.
        let (url, seen) = serve_seen(vec![(200, "42"), (409, "Version mismatch"), (200, "")]);
        let a = api(url);
        let e = a.upload_changes(&Tags::new(), &[], &[], &[]).unwrap_err().to_string();
        assert!(e.contains("409") && e.contains("Version mismatch"), "{e}");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen, ["PUT /api/0.6/changeset/create", "POST /api/0.6/changeset/42/upload", "PUT /api/0.6/changeset/42/close"]);
    }
    #[test]
    fn close_failing_after_an_upload_is_still_a_success() {
        // create → 42, upload → done, close → 500: the edits are on the
        // server, so reporting failure would have them sent again.
        let diff = r#"<diffResult><node old_id="-1" new_id="9" new_version="1"/></diffResult>"#;
        let a = api(serve(vec![(200, "42"), (200, diff), (500, "")]));
        let (cs, rows) = a.upload_changes(&Tags::new(), &[], &[], &[]).unwrap();
        assert_eq!((cs, rows.len()), (42, 1));
    }

    #[test]
    fn debug_output_hides_the_token() {
        let s = Server { name: "t".into(), url: "https://x".into(), token: Some("sekrit-value".into()), ..Default::default() };
        let shown = format!("{s:?}");
        assert!(!shown.contains("sekrit-value") && shown.contains("<hidden>"));
    }

    #[test]
    fn no_token_is_sent_over_plain_http_to_another_host() {
        let s = Server { name: "t".into(), url: "http://example.com".into(), token: Some("t".into()), ..Default::default() };
        let api = Api::new(s);
        assert!(api.auth(api.agent.get(&api.url("user/details"))).is_err());
        let s = Server { name: "t".into(), url: "http://localhost:3000".into(), token: Some("t".into()), ..Default::default() };
        let api = Api::new(s);
        assert!(api.auth(api.agent.get(&api.url("user/details"))).is_ok());
    }
}
