#!/usr/bin/env python3
"""An on-demand data proxy for the local OSM test server (openstreetmap-website
in Docker at http://localhost:3000), so the map anywhere can be browsed and
edited locally without copying the planet.

    python3 scripts/osm_ondemand.py serve [--port 3001]   # the proxy
    python3 scripts/osm_ondemand.py load --bbox=W,S,E,N    # import an area now
    python3 scripts/osm_ondemand.py purge [--max-age-hours 24]
    python3 scripts/osm_ondemand.py status

Every request is passed to the server unchanged. Before a map call (`GET
/api/0.6/map?bbox=` or `map.json`, the call Brisk and iD load data with), the
proxy imports each z15 tile the box touches that is not loaded yet, then
forwards the call. If a tile can't be imported, the call is answered 503 with
the reason instead, as an empty map would look like land with nothing on it.
Tiles come from Geofabrik extracts, never from the live OSM API: for each
tile it takes the smallest Geofabrik region that holds it (index-v1.json),
downloads that region's .osm.pbf at most once a day, cuts the tile with
`osmium extract --strategy complete_ways` and writes it straight into the
database with SQL. Entities already there (from a neighbouring tile, the
initial import or a local edit) are skipped, so a way crossing a tile edge is
stored once and comes back whole.

Imported entities belong to user mapedit_tester (1) and changeset 1, like
the initial import. Which tile brought in which entity is kept in the
`ondemand` schema of the same database. Once an hour, tiles not requested
for 24 h are purged: their entities are deleted from the current and history
tables unless another live tile has them, a kept way or relation still uses
them, or they were edited locally (changeset other than 1, or an id in the
local range). Tiles touching a pinned box (OSM_ONDEMAND_PINNED) are pinned: they are
treated as loaded without an import and never purged, so the benchmark data
is never changed.

Downloads and work files live in ~/osm-test-server/ondemand (OSM_ONDEMAND_DIR
to change). A region .osm.pbf unused for 3 days is deleted.

Needs: Docker (the openstreetmap-website compose project running) and
osmium-tool. Python 3 standard library only.
"""

import argparse
import hashlib
import http.client
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

DIR = os.environ.get("OSM_ONDEMAND_DIR", os.path.expanduser("~/osm-test-server/ondemand"))
PBF_DIR = os.path.join(DIR, "pbf")
DB_CONTAINER = os.environ.get("OSM_DB_CONTAINER", "openstreetmap-website-db-1")
UPSTREAM = (os.environ.get("OSM_UPSTREAM_HOST", "localhost"), int(os.environ.get("OSM_UPSTREAM_PORT", "3000")))
# The address the proxy listens on; 0.0.0.0 in its container (OSM_ONDEMAND_BIND).
BIND = os.environ.get("OSM_ONDEMAND_BIND", "127.0.0.1")
INDEX_URL = "https://download.geofabrik.de/index-v1.json"
USER_AGENT = "osm-ondemand-proxy/1 (local test server)"

Z = 15
# Boxes (W, S, E, N) that are never imported over and never purged, e.g. a
# benchmark area: OSM_ONDEMAND_PINNED="W,S,E,N;W,S,E,N". None by default.
PINNED_BOXES = [tuple(float(x) for x in b.split(",")) for b in os.environ.get("OSM_ONDEMAND_PINNED", "").split(";") if b.strip()]
# A map call touching more z15 tiles than this is forwarded without imports
# (the server refuses boxes over 0.25 square degrees anyway).
MAX_TILES_PER_REQUEST = 64
# Regions bigger than this are not downloaded (OSM_ONDEMAND_MAX_PBF_MB).
MAX_PBF_BYTES = int(os.environ.get("OSM_ONDEMAND_MAX_PBF_MB", "2048")) * 1024 * 1024
# Keep this much disk free after a download.
MIN_FREE_BYTES = 3 * 1024**3
PBF_MAX_AGE = 24 * 3600  # re-check Geofabrik at most once a day
PBF_KEEP_UNUSED = 3 * 24 * 3600
INDEX_MAX_AGE = 7 * 24 * 3600
FAILED_RETRY = 300

# Ids at or above these are created locally (the sequences start there).
LOCAL_MIN = {"n": 100_000_000_000, "w": 10_000_000_000, "r": 1_000_000_000}


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- database

def psql(sql, rows=False):
    """Runs SQL in the DB container in one transaction; returns stdout lines
    (tab-separated fields) when rows is set."""
    cmd = ["docker", "exec", "-i", DB_CONTAINER, "psql", "-U", "openstreetmap", "-d", "openstreetmap",
           "-v", "ON_ERROR_STOP=1", "-q", "-X", "-1", "-At", "-F", "\t", "-f", "-"]
    r = subprocess.run(cmd, input=sql.encode(), capture_output=True)
    if r.returncode != 0:
        raise RuntimeError("psql failed: " + r.stderr.decode(errors="replace").strip()[-2000:])
    out = r.stdout.decode()
    return [line.split("\t") for line in out.splitlines() if line] if rows else out


SCHEMA = """
CREATE SCHEMA IF NOT EXISTS ondemand;
CREATE TABLE IF NOT EXISTS ondemand.tiles (
  x int NOT NULL, y int NOT NULL,
  region text NOT NULL DEFAULT '',
  pinned boolean NOT NULL DEFAULT false,
  loaded_at timestamptz NOT NULL DEFAULT now(),
  last_requested timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (x, y));
CREATE TABLE IF NOT EXISTS ondemand.members (
  kind char(1) NOT NULL, id bigint NOT NULL, x int NOT NULL, y int NOT NULL,
  PRIMARY KEY (kind, id, x, y));
CREATE INDEX IF NOT EXISTS members_tile ON ondemand.members (x, y);
"""


def setup_db():
    sql = SCHEMA
    for t in pinned_tiles():
        sql += (f"INSERT INTO ondemand.tiles (x, y, region, pinned) VALUES ({t[0]}, {t[1]}, 'pinned', true) "
                "ON CONFLICT (x, y) DO UPDATE SET pinned = true;\n")
    psql(sql)


def copy_block(table, cols, rows):
    def esc(v):
        if v is None:
            return "\\N"
        s = str(v)
        return s.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("\r", "\\r")
    out = [f"COPY {table} ({', '.join(cols)}) FROM STDIN;"]
    out += ["\t".join(esc(v) for v in r) for r in rows]
    out.append("\\.")
    return "\n".join(out) + "\n"


# --------------------------------------------------------------- tile maths

def lon2x(lon, z=Z):
    return (lon + 180.0) / 360.0 * (1 << z)


def lat2y(lat, z=Z):
    lat = max(min(lat, 85.0511), -85.0511)
    r = math.radians(lat)
    return (1.0 - math.asinh(math.tan(r)) / math.pi) / 2.0 * (1 << z)


def x2lon(x, z=Z):
    return x / (1 << z) * 360.0 - 180.0


def y2lat(y, z=Z):
    return math.degrees(math.atan(math.sinh(math.pi * (1 - 2 * y / (1 << z)))))


def tile_bbox(t):
    x, y = t
    return (x2lon(x), y2lat(y + 1), x2lon(x + 1), y2lat(y))


def tiles_for_bbox(w, s, e, n, limit=None):
    """The z15 tiles a box touches, or None if there are more than limit
    (counted before the list is built, so a whole-world box costs nothing)."""
    if not all(math.isfinite(v) for v in (w, s, e, n)):
        return []
    # Map calls for a tile's own box give its edges to 7 decimals; pull them
    # in a little so a box doesn't touch the neighbours.
    eps = 1e-6
    w, s, e, n = w + eps, s + eps, e - eps, n - eps
    if w > e or s > n:
        return []
    last = (1 << Z) - 1
    x0, x1 = max(0, int(lon2x(w))), min(last, int(lon2x(e)))
    y0, y1 = max(0, int(lat2y(n))), min(last, int(lat2y(s)))
    if limit is not None and (x1 - x0 + 1) * (y1 - y0 + 1) > limit:
        return None
    return [(x, y) for x in range(x0, x1 + 1) for y in range(y0, y1 + 1)]


def pinned_tiles():
    out = set()
    for b in PINNED_BOXES:
        out.update(tiles_for_bbox(*b))
    return sorted(out)


def quadtile(lat, lon):
    """openstreetmap-website's QuadTile.tile_for_point."""
    x = round((lon + 180.0) * 65535 / 360.0)
    y = round((lat + 90.0) * 65535 / 180.0)
    t = 0
    for i in range(15, -1, -1):
        t = (t << 1) | ((x >> i) & 1)
        t = (t << 1) | ((y >> i) & 1)
    return t


# --------------------------------------------------------- Geofabrik regions

def fetch(url, path):
    # curl, not urllib: it uses the system's certificates (python.org's
    # Python has none until "Install Certificates" is run).
    tmp = path + ".part"
    r = subprocess.run(["curl", "-sSfL", "--retry", "2", "-A", USER_AGENT, "-o", tmp, url], capture_output=True)
    if r.returncode != 0:
        raise RuntimeError(f"download of {url} failed: {r.stderr.decode(errors='replace').strip()}")
    os.replace(tmp, path)


def head_size(url):
    r = subprocess.run(["curl", "-sSfLI", "-A", USER_AGENT, url], capture_output=True)
    if r.returncode != 0:
        raise RuntimeError(f"HEAD {url} failed: {r.stderr.decode(errors='replace').strip()}")
    sizes = re.findall(rb"(?im)^content-length:\s*(\d+)", r.stdout)
    return int(sizes[-1]) if sizes else 0


class Regions:
    def __init__(self):
        self.features = None
        self.cache = {}

    def load(self):
        if self.features is not None:
            return
        os.makedirs(DIR, exist_ok=True)
        path = os.path.join(DIR, "index-v1.json")
        if not os.path.exists(path) or time.time() - os.path.getmtime(path) > INDEX_MAX_AGE:
            log("downloading Geofabrik index")
            fetch(INDEX_URL, path)
        with open(path) as f:
            data = json.load(f)
        feats = []
        for ft in data["features"]:
            p, g = ft["properties"], ft.get("geometry")
            pbf = (p.get("urls") or {}).get("pbf")
            if not g or not pbf or g["type"] not in ("Polygon", "MultiPolygon"):
                continue
            polys = [g["coordinates"]] if g["type"] == "Polygon" else g["coordinates"]
            xs = [c[0] for poly in polys for c in poly[0]]
            ys = [c[1] for poly in polys for c in poly[0]]
            bb = (min(xs), min(ys), max(xs), max(ys))
            feats.append({"id": p["id"], "pbf": pbf, "polys": polys, "bbox": bb,
                          "area": (bb[2] - bb[0]) * (bb[3] - bb[1])})
        feats.sort(key=lambda f: f["area"])
        self.features = feats

    @staticmethod
    def inside(polys, lon, lat):
        for poly in polys:
            hit = False
            for ring in poly:  # even-odd over outer ring and holes
                j = len(ring) - 1
                for i in range(len(ring)):
                    xi, yi = ring[i][0], ring[i][1]
                    xj, yj = ring[j][0], ring[j][1]
                    if (yi > lat) != (yj > lat) and lon < (xj - xi) * (lat - yi) / (yj - yi) + xi:
                        hit = not hit
                    j = i
            if hit:
                return True
        return False

    def for_point(self, lon, lat):
        self.load()
        for f in self.features:  # smallest first
            b = f["bbox"]
            if b[0] <= lon <= b[2] and b[1] <= lat <= b[3] and self.inside(f["polys"], lon, lat):
                return f
        return None

    def for_tile(self, t):
        """The smallest regions covering the tile's corners and centre. A tile
        on a region border is cut from both sides rather than from a parent
        region many times bigger."""
        if t in self.cache:
            return self.cache[t]
        w, s, e, n = tile_bbox(t)
        dx, dy = (e - w) * 0.01, (n - s) * 0.01
        pts = [(w + dx, s + dy), (e - dx, s + dy), (w + dx, n - dy), (e - dx, n - dy), ((w + e) / 2, (s + n) / 2)]
        out = {}
        for lon, lat in pts:
            f = self.for_point(lon, lat)
            if f:
                out[f["id"]] = f
        self.cache[t] = list(out.values())
        return self.cache[t]


REGIONS = Regions()


def region_pbf(f):
    """The region's .osm.pbf, downloaded at most once a day."""
    os.makedirs(PBF_DIR, exist_ok=True)
    name = re.sub(r"[^A-Za-z0-9_.-]", "_", f["id"])
    path = os.path.join(PBF_DIR, name + ".osm.pbf")
    md5_path = path + ".md5"
    with open(path + ".used", "w"):
        pass  # touch: last time this region was needed
    if os.path.exists(path) and time.time() - os.path.getmtime(path) < PBF_MAX_AGE:
        return path
    url = f["pbf"]
    # Once a day: fetch the small md5 file and download only if it changed.
    try:
        fetch(url + ".md5", md5_path + ".new")
    except Exception as e:
        if os.path.exists(path):
            log(f"{f['id']}: md5 check failed ({e}); using the cached copy")
            return path
        raise
    want = open(md5_path + ".new").read().split()[0]
    have = open(md5_path).read().split()[0] if os.path.exists(md5_path) else None
    if os.path.exists(path) and want == have:
        os.utime(path)
        os.replace(md5_path + ".new", md5_path)
        return path
    size = head_size(url)
    if size > MAX_PBF_BYTES:
        raise RuntimeError(f"{f['id']} is {size >> 20} MB, over the {MAX_PBF_BYTES >> 20} MB limit")
    old = os.path.getsize(path) if os.path.exists(path) else 0
    if shutil.disk_usage(PBF_DIR).free + old - size < MIN_FREE_BYTES:
        raise RuntimeError(f"not enough disk for {f['id']} ({size >> 20} MB)")
    log(f"downloading {url} ({size >> 20} MB)")
    t0 = time.time()
    fetch(url, path + ".dl")
    h = hashlib.md5()
    with open(path + ".dl", "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != want:
        os.remove(path + ".dl")
        raise RuntimeError(f"{f['id']}: md5 mismatch")
    os.replace(path + ".dl", path)
    os.replace(md5_path + ".new", md5_path)
    log(f"downloaded {f['id']} in {time.time() - t0:.1f}s")
    return path


def clean_pbfs():
    if not os.path.isdir(PBF_DIR):
        return
    for name in os.listdir(PBF_DIR):
        if not name.endswith(".osm.pbf"):
            continue
        p = os.path.join(PBF_DIR, name)
        used = p + ".used"
        last = os.path.getmtime(used) if os.path.exists(used) else os.path.getmtime(p)
        if time.time() - last > PBF_KEEP_UNUSED:
            log(f"removing unused {name}")
            for q in (p, p + ".md5", used):
                if os.path.exists(q):
                    os.remove(q)


# ------------------------------------------------------------------ import

UNESC = re.compile(r"%([0-9a-fA-F]+)%")


def unesc(s):
    return UNESC.sub(lambda m: chr(int(m.group(1), 16)), s)


def parse_tags(s):
    out = []
    if s:
        for kv in s.split(","):
            k, _, v = kv.partition("=")
            out.append((unesc(k), unesc(v)))
    return out


def parse_opl(path, data):
    """Adds the file's entities to data[kind][id] = dict, keeping the newest
    version when regions overlap."""
    with open(path, encoding="utf-8") as f:
        for line in f:
            fields = line.rstrip("\n").split(" ")
            kind, eid = fields[0][0], int(fields[0][1:])
            e = {"tags": []}
            for fl in fields[1:]:
                if not fl:
                    continue
                c, v = fl[0], fl[1:]
                if c == "v":
                    e["ver"] = int(v)
                elif c == "d":
                    e["visible"] = v == "V"
                elif c == "t":
                    e["ts"] = v.rstrip("Z").replace("T", " ") or "1970-01-01 00:00:00"
                elif c == "T":
                    e["tags"] = parse_tags(v)
                elif c == "x":
                    e["lon"] = v
                elif c == "y":
                    e["lat"] = v
                elif c == "N":
                    e["nodes"] = [int(n[1:]) for n in v.split(",") if n]
                elif c == "M":
                    mem = []
                    for m in v.split(","):
                        if m:
                            ref, _, role = m.partition("@")
                            mem.append((ref[0], int(ref[1:]), unesc(role)))
                    e["members"] = mem
            if not e.get("visible", True) or eid < 0 or eid >= LOCAL_MIN[kind]:
                continue
            if kind == "n" and not (e.get("lat") and e.get("lon")):
                continue
            old = data[kind].get(eid)
            if old is None or old.get("ver", 0) < e.get("ver", 0):
                data[kind][eid] = e


MEMBER_TYPE = {"n": "Node", "w": "Way", "r": "Relation"}

IMPORT_SQL = """
CREATE TEMP TABLE s_n (id bigint PRIMARY KEY, lat int, lon int, ver bigint, ts timestamp, qt bigint) ON COMMIT DROP;
CREATE TEMP TABLE s_nt (id bigint, k text, v text) ON COMMIT DROP;
CREATE TEMP TABLE s_w (id bigint PRIMARY KEY, ver bigint, ts timestamp) ON COMMIT DROP;
CREATE TEMP TABLE s_wn (id bigint, node bigint, seq bigint) ON COMMIT DROP;
CREATE TEMP TABLE s_wt (id bigint, k text, v text) ON COMMIT DROP;
CREATE TEMP TABLE s_r (id bigint PRIMARY KEY, ver bigint, ts timestamp) ON COMMIT DROP;
CREATE TEMP TABLE s_rm (id bigint, mtype nwr_enum, member bigint, role text, seq int) ON COMMIT DROP;
CREATE TEMP TABLE s_rt (id bigint, k text, v text) ON COMMIT DROP;
CREATE TEMP TABLE s_m (kind char(1), id bigint, x int, y int) ON COMMIT DROP;
CREATE TEMP TABLE s_tiles (x int, y int, region text) ON COMMIT DROP;
{copies}
-- Only entities not there yet (from another tile, the initial import or a
-- local edit) are written.
CREATE TEMP TABLE new_n ON COMMIT DROP AS SELECT s.* FROM s_n s
  WHERE NOT EXISTS (SELECT 1 FROM current_nodes c WHERE c.id = s.id)
    AND NOT EXISTS (SELECT 1 FROM nodes h WHERE h.node_id = s.id);
INSERT INTO current_nodes (id, latitude, longitude, changeset_id, visible, timestamp, tile, version)
  SELECT id, lat, lon, 1, true, ts, qt, ver FROM new_n;
INSERT INTO nodes (node_id, latitude, longitude, changeset_id, visible, timestamp, tile, version)
  SELECT id, lat, lon, 1, true, ts, qt, ver FROM new_n;
INSERT INTO current_node_tags (node_id, k, v) SELECT t.id, t.k, t.v FROM s_nt t JOIN new_n USING (id);
INSERT INTO node_tags (node_id, version, k, v) SELECT t.id, n.ver, t.k, t.v FROM s_nt t JOIN new_n n USING (id);

-- A way goes in only if all its nodes are there (not deleted here).
CREATE TEMP TABLE new_w ON COMMIT DROP AS SELECT s.* FROM s_w s
  WHERE NOT EXISTS (SELECT 1 FROM current_ways c WHERE c.id = s.id)
    AND NOT EXISTS (SELECT 1 FROM ways h WHERE h.way_id = s.id)
    AND NOT EXISTS (SELECT 1 FROM s_wn wn WHERE wn.id = s.id
                    AND NOT EXISTS (SELECT 1 FROM current_nodes c WHERE c.id = wn.node AND c.visible));
INSERT INTO current_ways (id, changeset_id, timestamp, visible, version) SELECT id, 1, ts, true, ver FROM new_w;
INSERT INTO ways (way_id, changeset_id, timestamp, version, visible) SELECT id, 1, ts, ver, true FROM new_w;
INSERT INTO current_way_nodes (way_id, node_id, sequence_id) SELECT wn.id, wn.node, wn.seq FROM s_wn wn JOIN new_w USING (id);
INSERT INTO way_nodes (way_id, node_id, version, sequence_id) SELECT wn.id, wn.node, w.ver, wn.seq FROM s_wn wn JOIN new_w w USING (id);
INSERT INTO current_way_tags (way_id, k, v) SELECT t.id, t.k, t.v FROM s_wt t JOIN new_w USING (id);
INSERT INTO way_tags (way_id, version, k, v) SELECT t.id, w.ver, t.k, t.v FROM s_wt t JOIN new_w w USING (id);

CREATE TEMP TABLE new_r ON COMMIT DROP AS SELECT s.* FROM s_r s
  WHERE NOT EXISTS (SELECT 1 FROM current_relations c WHERE c.id = s.id)
    AND NOT EXISTS (SELECT 1 FROM relations h WHERE h.relation_id = s.id);
INSERT INTO current_relations (id, changeset_id, timestamp, visible, version) SELECT id, 1, ts, true, ver FROM new_r;
INSERT INTO relations (relation_id, changeset_id, timestamp, version, visible) SELECT id, 1, ts, ver, true FROM new_r;
INSERT INTO current_relation_members (relation_id, member_type, member_id, member_role, sequence_id)
  SELECT m.id, m.mtype, m.member, m.role, m.seq FROM s_rm m JOIN new_r USING (id);
INSERT INTO relation_members (relation_id, member_type, member_id, member_role, version, sequence_id)
  SELECT m.id, m.mtype, m.member, m.role, r.ver, m.seq FROM s_rm m JOIN new_r r USING (id);
INSERT INTO current_relation_tags (relation_id, k, v) SELECT t.id, t.k, t.v FROM s_rt t JOIN new_r USING (id);
INSERT INTO relation_tags (relation_id, version, k, v) SELECT t.id, r.ver, t.k, t.v FROM s_rt t JOIN new_r r USING (id);

-- A tile owns what it brought in, plus what other loaded tiles own. Entities
-- that were there before (the initial import, local edits) get no owner, so
-- the purge never touches them.
INSERT INTO ondemand.members (kind, id, x, y)
  SELECT m.kind, m.id, m.x, m.y FROM s_m m
  WHERE (m.kind = 'n' AND EXISTS (SELECT 1 FROM new_n n WHERE n.id = m.id))
     OR (m.kind = 'w' AND EXISTS (SELECT 1 FROM new_w w WHERE w.id = m.id))
     OR (m.kind = 'r' AND EXISTS (SELECT 1 FROM new_r r WHERE r.id = m.id))
     OR EXISTS (SELECT 1 FROM ondemand.members o WHERE o.kind = m.kind AND o.id = m.id)
  ON CONFLICT DO NOTHING;
INSERT INTO ondemand.tiles (x, y, region) SELECT x, y, region FROM s_tiles
  ON CONFLICT (x, y) DO UPDATE SET region = excluded.region, loaded_at = now(), last_requested = now();
SELECT (SELECT count(*) FROM new_n), (SELECT count(*) FROM new_w), (SELECT count(*) FROM new_r);
"""


def import_tiles(tiles):
    """Imports the given z15 tiles; returns {tile: region ids} for those done."""
    by_region = {}
    tile_regions = {}
    for t in tiles:
        regs = REGIONS.for_tile(t)
        tile_regions[t] = [f["id"] for f in regs]
        for f in regs:
            by_region.setdefault(f["id"], (f, []))[1].append(t)
    tmp = tempfile.mkdtemp(prefix="cut-", dir=DIR)
    try:
        per_tile = {t: {"n": {}, "w": {}, "r": {}} for t in tiles}
        for rid, (f, ts) in by_region.items():
            pbf = region_pbf(f)
            out = os.path.join(tmp, re.sub(r"[^A-Za-z0-9_.-]", "_", rid))
            os.makedirs(out)
            cfg = {"directory": out, "extracts": [
                {"output": f"{x}_{y}.opl", "output_format": "opl", "bbox": list(tile_bbox((x, y)))} for x, y in ts]}
            cfg_path = os.path.join(out, "cfg.json")
            with open(cfg_path, "w") as fh:
                json.dump(cfg, fh)
            t0 = time.time()
            r = subprocess.run(["osmium", "extract", "-c", cfg_path, "-s", "complete_ways", "--overwrite",
                                "--no-progress", pbf], capture_output=True)
            if r.returncode != 0:
                raise RuntimeError("osmium: " + r.stderr.decode(errors="replace").strip())
            log(f"cut {len(ts)} tile(s) from {rid} in {time.time() - t0:.2f}s")
            for x, y in ts:
                parse_opl(os.path.join(out, f"{x}_{y}.opl"), per_tile[(x, y)])
        rows = {k: [] for k in ("n", "nt", "w", "wn", "wt", "r", "rm", "rt", "m", "tiles")}
        seen = {"n": {}, "w": {}, "r": {}}
        for t, data in per_tile.items():
            rows["tiles"].append((t[0], t[1], ",".join(tile_regions[t])))
            for kind in ("n", "w", "r"):
                for eid, e in data[kind].items():
                    rows["m"].append((kind, eid, t[0], t[1]))
                    old = seen[kind].get(eid)
                    if old is None or old.get("ver", 0) < e.get("ver", 0):
                        seen[kind][eid] = e
        for eid, e in seen["n"].items():
            lat, lon = round(float(e["lat"]) * 1e7), round(float(e["lon"]) * 1e7)
            rows["n"].append((eid, lat, lon, e.get("ver", 1), e.get("ts", "1970-01-01 00:00:00"),
                              quadtile(lat / 1e7, lon / 1e7)))
            rows["nt"] += [(eid, k, v) for k, v in e["tags"]]
        for eid, e in seen["w"].items():
            rows["w"].append((eid, e.get("ver", 1), e.get("ts", "1970-01-01 00:00:00")))
            rows["wn"] += [(eid, n, i + 1) for i, n in enumerate(e.get("nodes", []))]
            rows["wt"] += [(eid, k, v) for k, v in e["tags"]]
        for eid, e in seen["r"].items():
            rows["r"].append((eid, e.get("ver", 1), e.get("ts", "1970-01-01 00:00:00")))
            rows["rm"] += [(eid, MEMBER_TYPE[k], m, role, i + 1) for i, (k, m, role) in enumerate(e.get("members", []))]
            rows["rt"] += [(eid, k, v) for k, v in e["tags"]]
        copies = "".join([
            copy_block("s_n", ["id", "lat", "lon", "ver", "ts", "qt"], rows["n"]),
            copy_block("s_nt", ["id", "k", "v"], rows["nt"]),
            copy_block("s_w", ["id", "ver", "ts"], rows["w"]),
            copy_block("s_wn", ["id", "node", "seq"], rows["wn"]),
            copy_block("s_wt", ["id", "k", "v"], rows["wt"]),
            copy_block("s_r", ["id", "ver", "ts"], rows["r"]),
            copy_block("s_rm", ["id", "mtype", "member", "role", "seq"], rows["rm"]),
            copy_block("s_rt", ["id", "k", "v"], rows["rt"]),
            copy_block("s_m", ["kind", "id", "x", "y"], rows["m"]),
            copy_block("s_tiles", ["x", "y", "region"], rows["tiles"]),
        ])
        t0 = time.time()
        res = psql(IMPORT_SQL.replace("{copies}", copies), rows=True)
        nn, nw, nr = res[-1]
        log(f"imported {len(tiles)} tile(s): {nn} new nodes, {nw} ways, {nr} relations "
            f"(of {len(rows['n'])}/{len(rows['w'])}/{len(rows['r'])} in the cut) in {time.time() - t0:.2f}s")
        return tile_regions
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# ------------------------------------------------------------------- purge

PURGE_SQL = """
-- Hold off API uploads (which write these tables) until the purge commits,
-- so an edit can't land between the local-edit checks and the deletes.
-- Reads still go through.
LOCK TABLE current_nodes, current_ways, current_relations IN SHARE ROW EXCLUSIVE MODE;
CREATE TEMP TABLE live ON COMMIT DROP AS SELECT x, y FROM ondemand.tiles
  WHERE pinned OR last_requested > now() - interval '{hours} hours';
CREATE TEMP TABLE stale ON COMMIT DROP AS SELECT x, y FROM ondemand.tiles
  WHERE NOT pinned AND last_requested <= now() - interval '{hours} hours';
-- Candidates: entities owned only by tiles that are stale or gone.
CREATE TEMP TABLE cand (kind char(1), id bigint, PRIMARY KEY (kind, id)) ON COMMIT DROP;
INSERT INTO cand SELECT DISTINCT m.kind, m.id FROM ondemand.members m
  WHERE NOT EXISTS (SELECT 1 FROM ondemand.members m2 JOIN live l ON l.x = m2.x AND l.y = m2.y
                    WHERE m2.kind = m.kind AND m2.id = m.id);
-- Never local objects or anything edited here.
DELETE FROM cand WHERE (kind = 'n' AND id >= {ln}) OR (kind = 'w' AND id >= {lw}) OR (kind = 'r' AND id >= {lr});
DELETE FROM cand c WHERE c.kind = 'n' AND EXISTS (SELECT 1 FROM current_nodes e WHERE e.id = c.id AND (e.changeset_id <> 1 OR NOT e.visible));
DELETE FROM cand c WHERE c.kind = 'w' AND EXISTS (SELECT 1 FROM current_ways e WHERE e.id = c.id AND (e.changeset_id <> 1 OR NOT e.visible));
DELETE FROM cand c WHERE c.kind = 'r' AND EXISTS (SELECT 1 FROM current_relations e WHERE e.id = c.id AND (e.changeset_id <> 1 OR NOT e.visible));
DELETE FROM cand c WHERE c.kind = 'n' AND EXISTS (SELECT 1 FROM nodes h WHERE h.node_id = c.id AND h.changeset_id <> 1);
DELETE FROM cand c WHERE c.kind = 'w' AND EXISTS (SELECT 1 FROM ways h WHERE h.way_id = c.id AND h.changeset_id <> 1);
DELETE FROM cand c WHERE c.kind = 'r' AND EXISTS (SELECT 1 FROM relations h WHERE h.relation_id = c.id AND h.changeset_id <> 1);
-- Keep whatever a kept way or relation uses, now or in any version in its
-- history (a local edit that dropped a node still points at it in the old
-- version), until nothing changes.
DO $$
DECLARE a int; b int; c3 int; d int;
BEGIN
  LOOP
    DELETE FROM cand c WHERE c.kind = 'n' AND EXISTS (
      SELECT 1 FROM current_way_nodes wn WHERE wn.node_id = c.id
        AND NOT EXISTS (SELECT 1 FROM cand c2 WHERE c2.kind = 'w' AND c2.id = wn.way_id));
    GET DIAGNOSTICS a = ROW_COUNT;
    DELETE FROM cand c WHERE c.kind = 'n' AND EXISTS (
      SELECT 1 FROM way_nodes wn WHERE wn.node_id = c.id
        AND NOT EXISTS (SELECT 1 FROM cand c2 WHERE c2.kind = 'w' AND c2.id = wn.way_id));
    GET DIAGNOSTICS b = ROW_COUNT;
    DELETE FROM cand c WHERE EXISTS (
      SELECT 1 FROM current_relation_members rm
      WHERE rm.member_id = c.id
        AND rm.member_type = (CASE c.kind WHEN 'n' THEN 'Node' WHEN 'w' THEN 'Way' ELSE 'Relation' END)::nwr_enum
        AND NOT EXISTS (SELECT 1 FROM cand c2 WHERE c2.kind = 'r' AND c2.id = rm.relation_id));
    GET DIAGNOSTICS c3 = ROW_COUNT;
    DELETE FROM cand c WHERE EXISTS (
      SELECT 1 FROM relation_members rm
      WHERE rm.member_id = c.id
        AND rm.member_type = (CASE c.kind WHEN 'n' THEN 'Node' WHEN 'w' THEN 'Way' ELSE 'Relation' END)::nwr_enum
        AND NOT EXISTS (SELECT 1 FROM cand c2 WHERE c2.kind = 'r' AND c2.id = rm.relation_id));
    GET DIAGNOSTICS d = ROW_COUNT;
    EXIT WHEN a + b + c3 + d = 0;
  END LOOP;
END $$;
CREATE TEMP TABLE cr ON COMMIT DROP AS SELECT id FROM cand WHERE kind = 'r';
CREATE TEMP TABLE cw ON COMMIT DROP AS SELECT id FROM cand WHERE kind = 'w';
CREATE TEMP TABLE cn ON COMMIT DROP AS SELECT id FROM cand WHERE kind = 'n';
DELETE FROM current_relation_tags WHERE relation_id IN (SELECT id FROM cr);
DELETE FROM current_relation_members WHERE relation_id IN (SELECT id FROM cr);
DELETE FROM current_relations WHERE id IN (SELECT id FROM cr);
DELETE FROM relation_tags WHERE relation_id IN (SELECT id FROM cr);
DELETE FROM relation_members WHERE relation_id IN (SELECT id FROM cr);
DELETE FROM relations WHERE relation_id IN (SELECT id FROM cr);
DELETE FROM current_way_tags WHERE way_id IN (SELECT id FROM cw);
DELETE FROM current_way_nodes WHERE way_id IN (SELECT id FROM cw);
DELETE FROM current_ways WHERE id IN (SELECT id FROM cw);
DELETE FROM way_tags WHERE way_id IN (SELECT id FROM cw);
DELETE FROM way_nodes WHERE way_id IN (SELECT id FROM cw);
DELETE FROM ways WHERE way_id IN (SELECT id FROM cw);
DELETE FROM current_node_tags WHERE node_id IN (SELECT id FROM cn);
DELETE FROM current_nodes WHERE id IN (SELECT id FROM cn);
DELETE FROM node_tags WHERE node_id IN (SELECT id FROM cn);
DELETE FROM nodes WHERE node_id IN (SELECT id FROM cn);
DELETE FROM ondemand.members m USING cand c WHERE m.kind = c.kind AND m.id = c.id;
-- Kept entities lose their stale owners only once a live tile also owns
-- them; otherwise the next purge looks at them again.
DELETE FROM ondemand.members m WHERE NOT EXISTS (SELECT 1 FROM live l WHERE l.x = m.x AND l.y = m.y)
  AND EXISTS (SELECT 1 FROM ondemand.members m2 JOIN live l ON l.x = m2.x AND l.y = m2.y
              WHERE m2.kind = m.kind AND m2.id = m.id);
DELETE FROM ondemand.tiles t USING stale s WHERE t.x = s.x AND t.y = s.y;
SELECT (SELECT count(*) FROM stale), (SELECT count(*) FROM cn), (SELECT count(*) FROM cw), (SELECT count(*) FROM cr);
"""


def purge(hours):
    sql = PURGE_SQL.format(hours=float(hours), ln=LOCAL_MIN["n"], lw=LOCAL_MIN["w"], lr=LOCAL_MIN["r"])
    t0 = time.time()
    tiles, n, w, r = psql(sql, rows=True)[-1]
    log(f"purge: {tiles} stale tile(s), deleted {n} nodes, {w} ways, {r} relations in {time.time() - t0:.2f}s")
    clean_pbfs()
    return int(tiles)


# ------------------------------------------------------------------- proxy

class State:
    def __init__(self):
        self.lock = threading.Lock()  # guards the fields below
        self.import_lock = threading.Lock()  # one import or purge at a time
        self.loaded = set()
        self.requested = {}  # tile -> unix time not yet written
        self.failed = {}  # tile -> (unix time, reason) of the last failure
        self.reload()

    def reload(self):
        rows = psql("SELECT x, y FROM ondemand.tiles;", rows=True)
        with self.lock:
            self.loaded = {(int(x), int(y)) for x, y in rows}

    def ensure(self, tiles):
        """Loads the tiles not loaded yet. Returns those still not loaded
        after a failed import, as {tile: (time of the failure, reason)}."""
        now = time.time()
        with self.lock:
            for t in tiles:
                self.requested[t] = now
            missing = [t for t in tiles if t not in self.loaded and now - self.failed.get(t, (0,))[0] > FAILED_RETRY]
        if missing:
            with self.import_lock:
                with self.lock:
                    missing = [t for t in missing if t not in self.loaded]
                if missing:
                    self.load(missing)
        with self.lock:
            return {t: self.failed[t] for t in tiles if t not in self.loaded and t in self.failed}

    def load(self, missing):
        """Imports tiles; the caller holds import_lock."""
        t0 = time.time()
        try:
            import_tiles(missing)
            with self.lock:
                self.loaded.update(missing)
                for t in missing:
                    self.failed.pop(t, None)
            log(f"loaded {len(missing)} new tile(s) in {time.time() - t0:.2f}s")
        except Exception as e:
            log(f"import failed for {missing}: {e}")
            with self.lock:
                for t in missing:
                    self.failed[t] = (time.time(), str(e))

    def flush(self):
        with self.lock:
            req, self.requested = self.requested, {}
            req = {t: ts for t, ts in req.items() if t in self.loaded}
        if req:
            vals = ",".join(f"({x},{y},to_timestamp({ts}))" for (x, y), ts in req.items())
            psql(f"UPDATE ondemand.tiles t SET last_requested = greatest(t.last_requested, v.ts) "
                 f"FROM (VALUES {vals}) v(x, y, ts) WHERE t.x = v.x AND t.y = v.y;")

    def purge(self, hours):
        with self.import_lock:
            # In the lock: a tile opened while this waited for an import
            # must count as used.
            self.flush()
            purge(hours)
            self.reload()


HOP = {"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailers",
       "transfer-encoding", "upgrade", "content-length"}
MAP_PATH = re.compile(r"^/api/0\.6/map(\.json|\.xml)?$")


def map_tiles(path):
    u = urlsplit(path)
    if not MAP_PATH.match(u.path):
        return None
    bbox = parse_qs(u.query).get("bbox")
    if not bbox:
        return None
    try:
        w, s, e, n = (float(v) for v in bbox[0].split(","))
    except ValueError:
        return None
    tiles = tiles_for_bbox(w, s, e, n, MAX_TILES_PER_REQUEST)
    if tiles is None:
        log(f"{u.path}: box covers over {MAX_TILES_PER_REQUEST} z15 tiles; forwarding without imports")
    return tiles


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    state = None

    def log_message(self, fmt, *args):
        pass

    def read_body(self):
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            out = b""
            while True:
                size = int(self.rfile.readline().split(b";")[0].strip(), 16)
                if size == 0:
                    while self.rfile.readline() not in (b"\r\n", b"\n", b""):
                        pass
                    return out
                out += self.rfile.read(size)
                self.rfile.readline()
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else None

    def refuse(self, status, msg, headers={}):
        """Answers with a plain-text error of the proxy's own."""
        msg = (msg + "\n").encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(msg)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(msg)

    def forward(self):
        t0 = time.time()
        tiles = map_tiles(self.path) if self.command in ("GET", "HEAD") else None
        failed = self.state.ensure(tiles) if tiles else None
        body = self.read_body()
        if failed:
            at, reason = min(failed.values())
            self.refuse(503, f"the area could not be imported: {reason}",
                        {"Retry-After": str(max(1, math.ceil(at + FAILED_RETRY - time.time())))})
            log(f"{self.command} {self.path} -> 503 ({len(failed)} of {len(tiles)} tile(s) not loaded)")
            return
        conn = http.client.HTTPConnection(*UPSTREAM, timeout=600)
        try:
            conn.putrequest(self.command, self.path, skip_host=True, skip_accept_encoding=True)
            for k, v in self.headers.items():
                if k.lower() not in HOP:
                    conn.putheader(k, v)
            if body is not None:
                conn.putheader("Content-Length", str(len(body)))
            conn.endheaders(body)
            resp = conn.getresponse()
            data = resp.read()
        except OSError as e:
            self.refuse(502, f"upstream {UPSTREAM[0]}:{UPSTREAM[1]} unreachable: {e}")
            return
        finally:
            conn.close()
        self.send_response_only(resp.status, resp.reason)
        for k, v in resp.getheaders():
            if k.lower() not in HOP:
                self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)
        if tiles:
            log(f"{self.command} {self.path} -> {resp.status} ({len(data)} B, {len(tiles)} tile(s)) "
                f"in {time.time() - t0:.2f}s")

    do_GET = do_POST = do_PUT = do_DELETE = do_HEAD = do_OPTIONS = do_PATCH = forward


def serve(args):
    setup_db()
    state = State()
    Handler.state = state

    def background():
        last_purge = 0.0
        while True:
            time.sleep(60)
            try:
                state.flush()
                state.reload()  # sees a purge or load run from the command line
                if time.time() - last_purge > args.purge_every_min * 60:
                    last_purge = time.time()
                    state.purge(args.max_age_hours)
            except Exception as e:
                log(f"background job failed: {e}")

    threading.Thread(target=background, daemon=True).start()
    srv = ThreadingHTTPServer((BIND, args.port), Handler)
    srv.daemon_threads = True
    log(f"proxy on http://localhost:{args.port} -> http://{UPSTREAM[0]}:{UPSTREAM[1]}; "
        f"{len(state.loaded)} tile(s) loaded; purging tiles idle {args.max_age_hours} h every {args.purge_every_min} min")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        state.flush()


def status(_args):
    setup_db()
    rows = psql("""SELECT pinned, count(*), min(last_requested)::timestamp(0), max(last_requested)::timestamp(0)
                   FROM ondemand.tiles GROUP BY pinned ORDER BY pinned;
                   SELECT kind, count(DISTINCT id) FROM ondemand.members GROUP BY kind ORDER BY kind;""", rows=True)
    for r in rows:
        print("\t".join(r))
    used = 0
    if os.path.isdir(DIR):
        for root, _, files in os.walk(DIR):
            used += sum(os.path.getsize(os.path.join(root, f)) for f in files)
    print(f"cache {DIR}: {used / 2**20:.0f} MB")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("serve")
    s.add_argument("--port", type=int, default=3001)
    s.add_argument("--max-age-hours", type=float, default=24)
    s.add_argument("--purge-every-min", type=float, default=60)
    p = sub.add_parser("purge")
    p.add_argument("--max-age-hours", type=float, default=24)
    ld = sub.add_parser("load")
    ld.add_argument("--bbox", required=True, help="W,S,E,N (write --bbox=-2.8,52.7,... when W is negative)")
    sub.add_parser("status")
    args = ap.parse_args()
    if args.cmd == "serve":
        serve(args)
    elif args.cmd == "purge":
        setup_db()
        purge(args.max_age_hours)
    elif args.cmd == "load":
        setup_db()
        tiles = tiles_for_bbox(*(float(v) for v in args.bbox.split(",")), limit=MAX_TILES_PER_REQUEST)
        if tiles is None:
            sys.exit(f"that box covers over {MAX_TILES_PER_REQUEST} z15 tiles; load it in parts")
        if State().ensure(tiles):
            sys.exit(1)  # the reason is in the log above
    else:
        status(args)


if __name__ == "__main__":
    main()
