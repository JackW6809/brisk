//! OSM XML: reading API responses and writing osmChange uploads.

use std::collections::HashSet;
use super::model::*;
use anyhow::{anyhow, Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;
use std::fmt::Write as _;

fn attrs(e: &BytesStart) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for a in e.attributes().with_checks(false) {
        let a = a?;
        let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let v = a.unescape_value()?.into_owned();
        out.insert(k, v);
    }
    Ok(out)
}

fn num<T: std::str::FromStr>(m: &HashMap<String, String>, k: &str) -> Result<T> {
    m.get(k)
        .ok_or_else(|| anyhow!("missing attribute {k}"))?
        .parse::<T>()
        .map_err(|_| anyhow!("bad attribute {k}"))
}

enum Open {
    None,
    Node(Node),
    Way(Way),
    Relation(Relation),
}

/// Parses an `<osm>` document (the /map, /node, /way... responses).
/// Entities with `visible="false"` are skipped. Anything that isn't a whole
/// document is an error: it says nothing about what is on the server.
pub fn parse_osm(bytes: &[u8]) -> Result<Graph> {
    Ok(parse_osm_answer(bytes)?.0)
}

/// `parse_osm`, and what the document lists as not visible: deleted.
pub fn parse_osm_answer(bytes: &[u8]) -> Result<(Graph, HashSet<ERef>)> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut g = Graph::default();
    let mut open = Open::None;
    let mut open_visible = true;
    let mut hidden = HashSet::new();
    let mut whole = false;

    loop {
        let ev = reader.read_event_into(&mut buf).context("reading OSM XML")?;
        let (e, empty) = match &ev {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            Event::End(e) => {
                let name = e.name();
                whole |= name.as_ref() == b"osm";
                if matches!(name.as_ref(), b"node" | b"way" | b"relation") {
                    finish(&mut g, &mut hidden, std::mem::replace(&mut open, Open::None), open_visible);
                }
                (None, false)
            }
            Event::Eof => break,
            _ => (None, false),
        };
        if let Some(e) = e {
            let name = e.name();
            whole |= empty && name.as_ref() == b"osm";
            match name.as_ref() {
                b"node" => {
                    let a = attrs(&e)?;
                    open_visible = a.get("visible").map(|v| v != "false").unwrap_or(true);
                    open = Open::Node(Node {
                        id: num(&a, "id")?,
                        version: num(&a, "version").unwrap_or(0),
                        lon: num(&a, "lon").unwrap_or(0.0),
                        lat: num(&a, "lat").unwrap_or(0.0),
                        tags: Tags::new(),
                    });
                    if empty {
                        finish(&mut g, &mut hidden, std::mem::replace(&mut open, Open::None), open_visible);
                    }
                }
                b"way" => {
                    let a = attrs(&e)?;
                    open_visible = a.get("visible").map(|v| v != "false").unwrap_or(true);
                    open = Open::Way(Way {
                        id: num(&a, "id")?,
                        version: num(&a, "version").unwrap_or(0),
                        nodes: Vec::new(),
                        tags: Tags::new(),
                    });
                    if empty {
                        finish(&mut g, &mut hidden, std::mem::replace(&mut open, Open::None), open_visible);
                    }
                }
                b"relation" => {
                    let a = attrs(&e)?;
                    open_visible = a.get("visible").map(|v| v != "false").unwrap_or(true);
                    open = Open::Relation(Relation {
                        id: num(&a, "id")?,
                        version: num(&a, "version").unwrap_or(0),
                        members: Vec::new(),
                        tags: Tags::new(),
                    });
                    if empty {
                        finish(&mut g, &mut hidden, std::mem::replace(&mut open, Open::None), open_visible);
                    }
                }
                b"tag" => {
                    let a = attrs(&e)?;
                    let (Some(k), Some(v)) = (a.get("k"), a.get("v")) else { continue };
                    let tags = match &mut open {
                        Open::Node(n) => &mut n.tags,
                        Open::Way(w) => &mut w.tags,
                        Open::Relation(r) => &mut r.tags,
                        Open::None => continue,
                    };
                    tags.insert(k.clone(), v.clone());
                }
                b"nd" => {
                    if let Open::Way(w) = &mut open {
                        let a = attrs(&e)?;
                        w.nodes.push(num(&a, "ref")?);
                    }
                }
                b"member" => {
                    if let Open::Relation(r) = &mut open {
                        let a = attrs(&e)?;
                        let kind = a
                            .get("type")
                            .and_then(|t| Kind::parse(t))
                            .ok_or_else(|| anyhow!("bad member type"))?;
                        r.members.push(Member {
                            kind,
                            id: num(&a, "ref")?,
                            role: a.get("role").cloned().unwrap_or_default(),
                        });
                    }
                }
                _ => {}
            }
        }
        buf.clear();
    }
    if !whole {
        return Err(anyhow!("the answer isn't a whole OSM document"));
    }
    Ok((g, hidden))
}

/// Puts a finished element in `g`, or notes it in `hidden` if not visible.
fn finish(g: &mut Graph, hidden: &mut HashSet<ERef>, open: Open, visible: bool) {
    let e = match open {
        Open::Node(n) => Entity::Node(n),
        Open::Way(w) => Entity::Way(w),
        Open::Relation(r) => Entity::Relation(r),
        Open::None => return,
    };
    if visible {
        g.put(e);
    } else {
        hidden.insert(e.eref());
    }
}

/// Escapes text for an XML attribute value.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\n' => o.push_str("&#10;"),
            '\r' => o.push_str("&#13;"),
            '\t' => o.push_str("&#9;"),
            // XML 1.0 can't carry other control characters, even as
            // references: the server would refuse the whole upload.
            c if (c as u32) < 0x20 || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => o.push(c),
        }
    }
    o
}

fn write_tags(out: &mut String, tags: &Tags) {
    for (k, v) in tags {
        let _ = writeln!(out, "      <tag k=\"{}\" v=\"{}\"/>", esc(k), esc(v));
    }
}

/// Writes one entity. `with_version` is false for creates.
pub fn write_entity(out: &mut String, e: &Entity, changeset: i64, with_version: bool) {
    let ver = |v: u32| if with_version { format!(" version=\"{v}\"") } else { String::new() };
    match e {
        Entity::Node(n) => {
            let _ = write!(
                out,
                "    <node id=\"{}\" changeset=\"{}\"{} lat=\"{:.7}\" lon=\"{:.7}\"",
                n.id,
                changeset,
                ver(n.version),
                n.lat,
                n.lon
            );
            if n.tags.is_empty() {
                out.push_str("/>\n");
            } else {
                out.push_str(">\n");
                write_tags(out, &n.tags);
                out.push_str("    </node>\n");
            }
        }
        Entity::Way(w) => {
            let _ = writeln!(out, "    <way id=\"{}\" changeset=\"{}\"{}>", w.id, changeset, ver(w.version));
            for nd in &w.nodes {
                let _ = writeln!(out, "      <nd ref=\"{nd}\"/>");
            }
            write_tags(out, &w.tags);
            out.push_str("    </way>\n");
        }
        Entity::Relation(r) => {
            let _ = writeln!(out, "    <relation id=\"{}\" changeset=\"{}\"{}>", r.id, changeset, ver(r.version));
            for m in &r.members {
                let _ = writeln!(
                    out,
                    "      <member type=\"{}\" ref=\"{}\" role=\"{}\"/>",
                    m.kind.as_str(),
                    m.id,
                    esc(&m.role)
                );
            }
            write_tags(out, &r.tags);
            out.push_str("    </relation>\n");
        }
    }
}

/// `list` with its relations reordered so each comes after the relations
/// of the list among its members (a loop keeps its first order). Other
/// entities keep their place; deletes list relations first, creates last.
fn relations_members_first(list: Vec<&Entity>) -> Vec<&Entity> {
    let at: Vec<usize> = (0..list.len()).filter(|&i| matches!(list[i], Entity::Relation(_))).collect();
    if at.len() < 2 {
        return list;
    }
    let index: HashMap<Id, usize> = at.iter().enumerate().map(|(k, &i)| (list[i].eref().id, k)).collect();
    // 0 unseen, 1 in progress, 2 placed.
    let mut state = vec![0u8; at.len()];
    let mut sorted = Vec::with_capacity(at.len());
    fn visit(k: usize, at: &[usize], list: &[&Entity], index: &HashMap<Id, usize>, state: &mut [u8], sorted: &mut Vec<usize>) {
        if state[k] != 0 {
            return;
        }
        state[k] = 1;
        if let Entity::Relation(r) = list[at[k]] {
            for m in r.members.iter().filter(|m| m.kind == Kind::Relation) {
                if let Some(&j) = index.get(&m.id) {
                    visit(j, at, list, index, state, sorted);
                }
            }
        }
        state[k] = 2;
        sorted.push(at[k]);
    }
    for k in 0..at.len() {
        visit(k, &at, &list, &index, &mut state, &mut sorted);
    }
    let mut out = list.clone();
    for (&slot, &from) in at.iter().zip(&sorted) {
        out[slot] = list[from];
    }
    out
}

fn order(e: &Entity) -> u8 {
    match e {
        Entity::Node(_) => 0,
        Entity::Way(_) => 1,
        Entity::Relation(_) => 2,
    }
}

/// Builds an osmChange document. Creates go nodes → ways → relations and
/// deletes go the other way round, so every reference resolves on the server.
pub fn write_osmchange(
    changeset: i64,
    create: &[Entity],
    modify: &[Entity],
    delete: &[Entity],
) -> String {
    let mut out = String::from("<osmChange version=\"0.6\" generator=\"brisk\">\n");
    let mut c: Vec<&Entity> = create.iter().collect();
    c.sort_by_key(|e| (order(e), std::cmp::Reverse(e.eref().id)));
    // A new relation can hold a newer one: members must exist first.
    let c = relations_members_first(c);
    if !c.is_empty() {
        out.push_str("  <create>\n");
        for e in c {
            write_entity(&mut out, e, changeset, false);
        }
        out.push_str("  </create>\n");
    }
    let mut m: Vec<&Entity> = modify.iter().collect();
    m.sort_by_key(|e| order(e));
    if !m.is_empty() {
        out.push_str("  <modify>\n");
        for e in m {
            write_entity(&mut out, e, changeset, true);
        }
        out.push_str("  </modify>\n");
    }
    let mut d: Vec<&Entity> = delete.iter().collect();
    d.sort_by_key(|e| std::cmp::Reverse(order(e)));
    // A relation still in a parent can't go (if-unused skips it): parents first.
    let mut d = relations_members_first(d);
    let rels = d.iter().filter(|e| matches!(e, Entity::Relation(_))).count();
    d[..rels].reverse();
    if !d.is_empty() {
        out.push_str("  <delete if-unused=\"true\">\n");
        for e in d {
            write_entity(&mut out, e, changeset, true);
        }
        out.push_str("  </delete>\n");
    }
    out.push_str("</osmChange>\n");
    out
}

/// One row of a diffResult: old id → new id and version (None when deleted).
#[derive(Clone, Debug, PartialEq)]
pub struct DiffRow {
    pub kind: Kind,
    pub old_id: Id,
    pub new_id: Option<Id>,
    pub new_version: Option<u32>,
}

pub fn parse_diff_result(bytes: &[u8]) -> Result<Vec<DiffRow>> {
    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut rows = Vec::new();
    // Without its end, the reply was cut short (or isn't one at all).
    let mut whole = false;
    loop {
        let event = reader.read_event_into(&mut buf)?;
        match &event {
            Event::End(e) => whole |= e.name().as_ref() == b"diffResult",
            Event::Empty(e) => whole |= e.name().as_ref() == b"diffResult",
            _ => {}
        }
        match event {
            Event::Start(e) | Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if let Some(kind) = Kind::parse(&name) {
                    let a = attrs(&e)?;
                    rows.push(DiffRow {
                        kind,
                        old_id: num(&a, "old_id")?,
                        new_id: a.get("new_id").and_then(|v| v.parse().ok()),
                        new_version: a.get("new_version").and_then(|v| v.parse().ok()),
                    });
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !whole {
        anyhow::bail!("incomplete diffResult");
    }
    Ok(rows)
}

/// Deletions the server skipped. Deletes are sent `if-unused`, as iD does:
/// a node or way someone else has meanwhile put in a way or relation is
/// left in place, and its diffResult row keeps a new id and version
/// instead of having none.
pub fn skipped_deletes(delete: &[Entity], rows: &[DiffRow]) -> Vec<ERef> {
    let mut out: Vec<ERef> = rows
        .iter()
        .filter(|r| r.new_id.is_some() && delete.iter().any(|e| e.eref() == ERef { kind: r.kind, id: r.old_id }))
        .map(|r| ERef { kind: r.kind, id: r.old_id })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The `<osm><changeset>` body for changeset/create.
pub fn changeset_xml(tags: &Tags) -> String {
    let mut out = String::from("<osm>\n  <changeset>\n");
    for (k, v) in tags {
        let _ = writeln!(out, "    <tag k=\"{}\" v=\"{}\"/>", esc(k), esc(v));
    }
    out.push_str("  </changeset>\n</osm>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<osm version="0.6">
 <bounds minlat="52.6" minlon="-2.5" maxlat="52.7" maxlon="-2.4"/>
 <node id="1" version="2" lat="52.65" lon="-2.45"/>
 <node id="2" version="1" lat="52.66" lon="-2.44">
  <tag k="name" v="A &amp; B"/>
 </node>
 <node id="3" visible="false" version="3" lat="0" lon="0"/>
 <way id="10" version="4">
  <nd ref="1"/>
  <nd ref="2"/>
  <tag k="highway" v="residential"/>
 </way>
 <relation id="100" version="1">
  <member type="way" ref="10" role="outer"/>
  <tag k="type" v="multipolygon"/>
 </relation>
</osm>"#;

    #[test]
    fn parses_map() {
        let g = parse_osm(SAMPLE.as_bytes()).unwrap();
        assert_eq!(g.nodes.len(), 2);
        assert_eq!(g.nodes[&2].tags["name"], "A & B");
        assert_eq!(g.ways[&10].nodes, vec![1, 2]);
        assert_eq!(g.ways[&10].version, 4);
        assert_eq!(g.relations[&100].members[0].role, "outer");
    }

    #[test]
    fn osmchange_round_trip() {
        let g = parse_osm(SAMPLE.as_bytes()).unwrap();
        let n = Entity::Node(Node { id: -1, version: 0, lon: -2.4, lat: 52.6, tags: Tags::new() });
        let w = Entity::Way(g.ways[&10].clone());
        let d = Entity::Node(g.nodes[&1].clone());
        let x = write_osmchange(7, &[n], &[w], &[d]);
        assert!(x.contains("<node id=\"-1\" changeset=\"7\" lat=\"52.6000000\" lon=\"-2.4000000\"/>"));
        assert!(x.contains("<way id=\"10\" changeset=\"7\" version=\"4\">"));
        assert!(x.contains("<delete if-unused=\"true\">"));
        // The document must parse back.
        let mut r = Reader::from_str(&x);
        loop {
            if r.read_event().unwrap() == Event::Eof { break }
        }
    }

    #[test]
    fn diff_result() {
        let x = r#"<diffResult version="0.6"><node old_id="-1" new_id="55" new_version="1"/><way old_id="10" new_id="10" new_version="5"/><node old_id="1"/></diffResult>"#;
        let rows = parse_diff_result(x.as_bytes()).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].new_id, Some(55));
        assert_eq!(rows[2].new_id, None);
    }

    #[test]
    fn skipped_deletes_are_found() {
        // As the local server answers: node 7 was still in a way, so it stays.
        let x = r#"<diffResult version="0.6"><node old_id="7" new_id="7" new_version="1"/><node old_id="8"/><way old_id="9" new_id="9" new_version="3"/></diffResult>"#;
        let rows = parse_diff_result(x.as_bytes()).unwrap();
        let del = |id| Entity::Node(Node { id, version: 1, lon: 0.0, lat: 0.0, tags: Tags::new() });
        // Way 9 was modified, not deleted: not a skipped delete.
        assert_eq!(skipped_deletes(&[del(7), del(8)], &rows), vec![ERef::node(7)]);
        assert!(skipped_deletes(&[del(8)], &rows).is_empty());
    }

    #[test]
    fn esc_escapes_markup_and_whitespace_controls() {
        assert_eq!(esc("a&b<c>d\"e'f"), "a&amp;b&lt;c&gt;d&quot;e&apos;f");
        assert_eq!(esc("l1\nl2\r\tx"), "l1&#10;l2&#13;&#9;x");
        assert_eq!(esc("plain ünï"), "plain ünï");
    }

    #[test]
    fn changeset_xml_lists_escaped_tags_in_key_order() {
        let mut t = Tags::new();
        t.insert("comment".into(), "Fix \"A\" & B".into());
        t.insert("created_by".into(), "Brisk".into());
        assert_eq!(
            changeset_xml(&t),
            "<osm>\n  <changeset>\n    <tag k=\"comment\" v=\"Fix &quot;A&quot; &amp; B\"/>\n    <tag k=\"created_by\" v=\"Brisk\"/>\n  </changeset>\n</osm>\n"
        );
    }

    #[test]
    fn osmchange_write_then_parse_keeps_way_nodes_tags_and_members() {
        let mut t = Tags::new();
        t.insert("name".into(), "A & \"B\"".into());
        let w = Entity::Way(Way { id: -2, version: 0, nodes: vec![-1, 5, -1], tags: t.clone() });
        let r = Entity::Relation(Relation { id: 7, version: 3, members: vec![Member { kind: Kind::Way, id: -2, role: "outer".into() }], tags: t.clone() });
        let x = write_osmchange(9, std::slice::from_ref(&w), std::slice::from_ref(&r), &[]);
        assert!(x.contains("<create>") && x.contains("<modify>"));
        assert!(x.contains("<nd ref=\"-1\"/>") && x.contains("<nd ref=\"5\"/>"));
        assert!(x.contains("<member type=\"way\" ref=\"-2\" role=\"outer\"/>"));
        assert!(x.contains("v=\"A &amp; &quot;B&quot;\""));
        assert!(!x.contains("<delete"));
        // Creates carry no version attribute, modifies do.
        assert!(x.contains("<way id=\"-2\" changeset=\"9\">"));
        assert!(x.contains("<relation id=\"7\" changeset=\"9\" version=\"3\">"));
    }

    #[test]
    fn parse_osm_skips_invisible_nodes_and_reads_tags_and_members() {
        let g = parse_osm(SAMPLE.as_bytes()).unwrap();
        assert!(!g.nodes.contains_key(&3));
        assert_eq!(g.nodes[&1].version, 2);
        assert_eq!((g.nodes[&2].lat, g.nodes[&2].lon), (52.66, -2.44));
        assert_eq!(g.ways[&10].tags["highway"], "residential");
        assert_eq!(g.relations[&100].tags["type"], "multipolygon");
        assert_eq!(g.relations[&100].members, vec![Member { kind: Kind::Way, id: 10, role: "outer".into() }]);
    }

    #[test]
    fn parse_osm_of_garbage_is_an_error_or_empty() {
        if let Ok(g) = parse_osm(b"<osm><node id=\"x\"") {
            assert!(g.is_empty());
        }
        assert!(parse_osm(b"<osm version=\"0.6\"></osm>").unwrap().is_empty());
    }

    #[test]
    fn diff_result_reads_versions_and_empty_input() {
        let rows = parse_diff_result(br#"<diffResult><relation old_id="-3" new_id="12" new_version="1"/></diffResult>"#).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].new_id, Some(12));
        assert_eq!(rows[0].new_version, Some(1));
        assert!(parse_diff_result(b"<diffResult/>").unwrap().is_empty());
    }
    fn rel(id: Id, members: &[Id]) -> Entity {
        let members = members.iter().map(|&m| Member { kind: Kind::Relation, id: m, role: String::new() }).collect();
        Entity::Relation(Relation { id, version: 1, members, tags: Tags::new() })
    }

    fn rel_order(x: &str) -> Vec<String> {
        x.lines().filter_map(|l| l.trim().strip_prefix("<relation id=\"")).map(|l| l.split('"').next().unwrap().to_string()).collect()
    }

    #[test]
    fn created_relations_come_after_their_relation_members() {
        // -1 was made first, then -2 was added to it: -2 must exist first.
        let x = write_osmchange(1, &[rel(-1, &[-2]), rel(-2, &[])], &[], &[]);
        assert_eq!(rel_order(&x), ["-2", "-1"]);
        // A loop doesn't hang or drop anything.
        let x = write_osmchange(1, &[rel(-1, &[-2]), rel(-2, &[-1])], &[], &[]);
        assert_eq!(rel_order(&x).len(), 2);
    }

    #[test]
    fn deleted_relations_go_before_their_relation_members() {
        // 200 holds 100: deleting 100 first is refused (if-unused skips it).
        let x = write_osmchange(1, &[], &[], &[rel(100, &[]), rel(200, &[100])]);
        assert_eq!(rel_order(&x), ["200", "100"]);
    }

    #[test]
    fn esc_drops_characters_xml_cannot_carry() {
        assert_eq!(esc("a\u{1}b\u{b}c\u{1f}d\u{fffe}"), "abcd");
    }

    #[test]
    fn many_attributes_parse_in_linear_time() {
        // quick-xml's duplicate-attribute check is quadratic
        // (RUSTSEC-2026-0194); Brisk turns it off.
        let attrs: String = (0..100_000).map(|i| format!(" a{i}=\"\"")).collect();
        let xml = format!("<osm><node id=\"1\" lat=\"1\" lon=\"2\"{attrs}/></osm>");
        let t = std::time::Instant::now();
        assert_eq!(parse_osm(xml.as_bytes()).unwrap().nodes.len(), 1);
        assert!(t.elapsed() < std::time::Duration::from_secs(3), "took {:?}", t.elapsed());
    }
}
