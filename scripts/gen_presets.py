#!/usr/bin/env python3
"""Builds assets/presets.json for brisk from an iD checkout.

Usage: python3 scripts/gen_presets.py /path/to/iD

Reads iD's tagging-schema presets, fields and defaults (with English
strings) and the icon sprites in dist/img, and writes one JSON file:
  {"presets": [{id, name, terms, tags, addTags, removeTags, geometry, icon,
                score, searchable, locationSet, fields, moreFields}],
   "fields": {id: {key, keys, type, label, placeholder, options, geometry,
                   minValue, maxValue, increment, snake_case, caseSensitive,
                   default, customValues, locationSet}},
   "defaults": {geometry: [preset ids]},
   "icons": {icon_name: "<svg ...>"}}
Field lists are resolved the way iD does it: "{other}" pulls in another
preset's list, and a preset without a list inherits its parent's.
Only icons that some preset uses are kept.
"""
import json, re, sys, pathlib

root = pathlib.Path(sys.argv[1])
schema = root / "node_modules/@openstreetmap/id-tagging-schema/dist"
presets = json.loads((schema / "presets.min.json").read_text())
en_all = json.loads((schema / "translations/en.min.json").read_text())["en"]["presets"]
en = en_all["presets"]
en_fields = en_all["fields"]
fields = json.loads((schema / "fields.min.json").read_text())
categories = json.loads((schema / "preset_categories.min.json").read_text())
defaults = json.loads((schema / "preset_defaults.min.json").read_text())


def resolve(pid, which, seen=()):
    """iD's preset field inheritance."""
    p = presets.get(pid)
    if p is None or pid in seen:
        return []
    ids = p.get(which)
    if ids is None:
        parent = pid.rsplit("/", 1)[0] if "/" in pid else None
        return resolve(parent, which, seen + (pid,)) if parent else []
    out = []
    for f in ids:
        if f.startswith("{") and f.endswith("}"):
            out += resolve(f[1:-1], which, seen + (pid,))
        else:
            out.append(f)
    return list(dict.fromkeys(out))


universal = [k for k, v in fields.items() if v.get("universal")]
used_fields = set()

out = []
used = set()
for pid, p in presets.items():
    icon = p.get("icon", "")
    entry = {
        "id": pid,
        "name": en.get(pid, {}).get("name", pid),
        "tags": p.get("tags", {}),
        "geometry": p.get("geometry", []),
    }
    t = en.get(pid, {})
    terms = [w.lower() for w in t.get("aliases", []) + t.get("terms", [])]
    if terms:
        entry["terms"] = terms
    if p.get("removeTags"):
        entry["removeTags"] = p["removeTags"]
    fl = [f for f in resolve(pid, "fields") if f in fields]
    more = [f for f in resolve(pid, "moreFields") + universal if f in fields and f not in fl]
    more = list(dict.fromkeys(more))
    if fl:
        entry["fields"] = fl
    if more:
        entry["moreFields"] = more
    used_fields.update(fl, more)
    if icon:
        entry["icon"] = icon
        used.add(icon)
    if p.get("addTags"):
        entry["addTags"] = p["addTags"]
    if p.get("replacement"):
        entry["replacement"] = p["replacement"]
    if "matchScore" in p:
        entry["score"] = p["matchScore"]
    if p.get("searchable") is False:
        entry["searchable"] = False
    loc = p.get("locationSet")
    if loc and loc.get("include") != ["Planet"] or loc and loc.get("exclude"):
        # Regional presets: where iD offers them (country codes, Q-ids).
        entry["locationSet"] = {k: [c.lower() for c in loc.get(k, [])] for k in ("include", "exclude") if loc.get(k)}
    out.append(entry)

# iD's own UI icons, for the toolbar and map controls.
used.update("iD-icon-" + n for n in (
    "point line area undo redo save plus minus search layers data alert help close "
    "framed-dot relation vertex error info wrench up down geolocate").split())

icons = {}
sym = re.compile(r'<symbol([^>]*)>(.*?)</symbol>', re.S)
for sprite in (root / "dist/img").glob("*-sprite.svg"):
    for attrs, body in sym.findall(sprite.read_text()):
        m = re.search(r'id="([^"]+)"', attrs)
        vb = re.search(r'viewBox="([^"]+)"', attrs)
        if not m or m.group(1) not in used:
            continue
        icons[m.group(1)] = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb.group(1) if vb else "0 0 15 15"}">{body}</svg>'

# Font Awesome icons the toolbar uses (from iD's node_modules).
for key, mod in (("fas-pen-to-square", "faPenToSquare"),):
    js = (root / "node_modules/@fortawesome/free-solid-svg-icons" / f"{mod}.js").read_text()
    w = re.search(r"var width = (\d+)", js).group(1)
    h = re.search(r"var height = (\d+)", js).group(1)
    d = re.search(r"var svgPathData = '([^']+)'", js).group(1)
    icons[key] = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}"><path d="{d}" fill="currentColor"/></svg>'

out_fields = {}
for fid in sorted(used_fields):
    f = fields[fid]
    t = en_fields.get(fid, {})
    opts = f.get("options") or list((t.get("options") or {}).keys())
    labels = t.get("options") or {}
    def label(v):
        l = labels.get(v, v)
        return l.get("title", v) if isinstance(l, dict) else l
    entry = {"type": f.get("type", "text"), "label": t.get("label", fid)}
    for k in ("key", "keys", "geometry", "prerequisiteTag", "minValue", "maxValue", "increment",
              "snake_case", "caseSensitive", "default", "customValues"):
        if k in f:
            entry[k] = f[k]
    loc = f.get("locationSet")
    if loc and loc.get("include") != ["Planet"] or loc and loc.get("exclude"):
        # Regional fields (e.g. the four "Crossing Markings"): one per place.
        entry["locationSet"] = {k: [c.lower() for c in loc.get(k, [])] for k in ("include", "exclude") if loc.get(k)}
    if t.get("placeholder"):
        entry["placeholder"] = t["placeholder"]
    if opts:
        entry["options"] = [[o, label(o)] for o in opts]
    out_fields[fid] = entry


def expand(ids):
    res = []
    for i in ids:
        if i.startswith("category-"):
            res += expand(categories.get(i, {}).get("members", []))
        elif i in presets:
            res.append(i)
    return list(dict.fromkeys(res))


out_defaults = {g: expand(ids) for g, ids in defaults.items()}

dest = pathlib.Path(__file__).resolve().parent.parent / "assets/presets.json"
dest.write_text(json.dumps({"presets": out, "fields": out_fields, "defaults": out_defaults, "icons": icons}, separators=(",", ":")))
print(f"{len(out)} presets, {len(out_fields)} fields, {len(icons)}/{len(used)} icons -> {dest} ({dest.stat().st_size // 1024} KB)")

# iD's deprecated-tag rules, for the "outdated tags" check.
dep = pathlib.Path(__file__).resolve().parent.parent / "assets/deprecated.json"
dep.write_text((schema / "deprecated.min.json").read_text())
print(f"deprecated rules -> {dep}")
