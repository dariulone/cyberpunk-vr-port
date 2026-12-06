r"""The weapon meshes weapon_shapes.exe makes solid: the extracted ones but for what has no body of its own.

    py -3.13 -B tools/weapon_shapes/list.py build/weapon_shapes/raw_base build/weapon_shapes/raw_ep1 > build/weapon_shapes/list.txt

The roots hold what WolvenKit's find_and_extract wrote for `weapons\\(firearms|attachments)\\.*\.mesh$` of the base game's and
the expansion's archives. A line is "<file>|<depot path>".
"""
import re
import sys
from pathlib import Path

NOT_SOLID = re.compile(r'decal|shadow|diode|glass|display|indicator|neon|casing|_fx|crosshair|gwent|proxy|_[dn]\d\d(_|\.)|_lod|holo|screen|lens|'
                       r'emissive|missile|discharge|gradient|_cap\.|_tube\.|shard', re.I)
seen = {}
for root in map(Path, sys.argv[1:]):
    for f in sorted(root.rglob('*.mesh')):
        depot = str(f.relative_to(root)).replace('/', '\\').lower()
        if not NOT_SOLID.search(f.name):
            seen[depot] = f.resolve()
sys.stdout.reconfigure(newline='\n')
for depot, f in sorted(seen.items()):
    print(f'{f}|{depot}')
