#!/usr/bin/env python3
"""Import the design avatar catalog and its images into server/assets/avatars.

Usage: sync-avatars.py ../design
Character worlds list their items; generated worlds have per_category avatars.
"""
import json
from pathlib import Path
import shutil
import sys

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "server/assets/avatars"


def main(design):
    roku = Path(design) / "assets/roku/roku"
    source = json.loads((roku / "data/avatar-catalog.json").read_text())
    images = {}
    worlds = []
    for category in source["categories"]:
        style = category["style"]
        items = category.get("items")
        if items is None:
            count = source["per_category"]
            files = [roku / f"images/avatar-catalog/{style}-{n}.png" for n in range(1, count + 1)]
        else:
            count = len(items)
            files = [roku / "images" / item["local"].removeprefix("pkg:/images/") for item in items]
        worlds.append({"id": style, "name": category["name"], "count": count, "generated": items is None})
        for choice, file in enumerate(files, 1):
            images[f"{style}-{choice}.png"] = file
    if sum(world["count"] for world in worlds) != source["total"]:
        raise SystemExit("Catalog total does not match its worlds")
    if DEST.exists():
        shutil.rmtree(DEST)
    DEST.mkdir(parents=True)
    for name, file in images.items():
        shutil.copyfile(file, DEST / name)
    catalog = {"version": source["version"], "worlds": worlds}
    (DEST / "catalog.json").write_text(json.dumps(catalog, indent=2) + "\n")
    print(f"Catalog v{source['version']}: {len(worlds)} worlds, {len(images)} images")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    main(sys.argv[1])
