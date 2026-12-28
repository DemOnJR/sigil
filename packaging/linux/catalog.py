#!/usr/bin/env python3
"""Turn Sigil's AppStream metainfo file into a catalog file (DEP-11), printed to stdout.

Ubuntu's App Center reads catalogs only: with this one it lists Sigil by its name and icon.
"""
import json
import re
import sys
import xml.etree.ElementTree as ET

# Pictures are named from here on: without an address of its own the catalog gets that of another.
SITE = "https://poe2.pbcv.dev/"
root = ET.parse(sys.argv[1]).getroot()


def text(path):
    return " ".join(root.find(path).text.split())


def markup(element):
    """The description's paragraphs and lists, on one line."""
    inner = "".join(ET.tostring(child, encoding="unicode") for child in element)
    return re.sub(r">\s+<", "><", " ".join(inner.split()))


def image(element):
    assert element.text.startswith(SITE), element.text
    return {"url": element.text.removeprefix(SITE), "width": int(element.get("width")), "height": int(element.get("height"))}


def write(value, indent=0):
    """Block YAML; every text is quoted as in JSON, which YAML reads the same."""
    pad = "  " * indent
    items = value.items() if isinstance(value, dict) else (("-", v) for v in value)
    for key, item in items:
        head = pad + ("-" if key == "-" else key + ":")
        if isinstance(item, dict) and key == "-":
            first, *rest = write(item, indent + 1)
            yield head + " " + first.lstrip()
            yield from rest
        elif isinstance(item, (dict, list)):
            yield head
            yield from write(item, indent + 1)
        else:
            yield head + " " + json.dumps(item, ensure_ascii=False)


release = root.find("releases/release")
header = {"File": "DEP-11", "Version": "1.0", "Origin": "sigil-poe2", "MediaBaseUrl": SITE.rstrip("/"), "Priority": 0}
component = {
    "Type": root.get("type"),
    "ID": text("id"),
    "Package": text("pkgname"),
    "Name": {"C": text("name")},
    "Summary": {"C": text("summary")},
    "Description": {"C": markup(root.find("description"))},
    # The old way to name the developer, which App Center reads, and the new one.
    "DeveloperName": {"C": text("developer/name")},
    "Developer": {"id": root.find("developer").get("id"), "name": {"C": text("developer/name")}},
    "ProjectLicense": text("project_license"),
    "Categories": [c.text for c in root.findall("categories/category")],
    "Keywords": {"C": [k.text for k in root.findall("keywords/keyword")]},
    # Only what every App Center knows: one it doesn't makes it drop the whole catalog.
    "Url": {u.get("type"): u.text for u in root.findall("url") if u.get("type") in ("homepage", "bugtracker", "contact")},
    "Icon": {
        "stock": text("icon[@type='stock']"),
        "remote": [image(root.find("icon[@type='remote']"))],
    },
    "Launchable": {"desktop-id": [text("launchable")]},
    "Screenshots": [
        {
            "default": s.get("type") == "default",
            "caption": {"C": s.find("caption").text},
            "source-image": image(s.find("image")),
        }
        for s in root.findall("screenshots/screenshot")
    ],
    "Releases": [{"version": release.get("version"), "type": "stable", "unix-timestamp": int(release.get("timestamp"))}],
}
for document in (header, component):
    print("---")
    print("\n".join(write(document)))
