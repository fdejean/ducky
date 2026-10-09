"""Pack a recorded tape into tape.js: rows are stored once and frames index them."""
import json, sys

def pack(path):
    tape = json.load(open(path))
    rows, index, frames, last = [], {}, [], None
    for frame in tape["frames"]:
        ids = []
        for row in frame["rows"]:
            # A run is [cells, fg, bg, flags]; cells stay a list because a cell
            # can hold more than one code point.
            key = json.dumps(row, ensure_ascii=False, separators=(",", ":"))
            if key not in index:
                index[key] = len(rows)
                rows.append([["".join(c) if all(len(x) == 1 for x in c) else c, fg, bg, fl] for c, fg, bg, fl in row])
            ids.append(index[key])
        state = (ids, frame["cursor"])
        if state == last:
            continue
        last = state
        frames.append({"t": frame["t"], "c": frame["cursor"], "r": ids})
    return {"width": tape["width"], "height": tape["height"], "rows": rows,
            "frames": frames, "marks": {m["name"]: m["t"] for m in tape["marks"]}}

story, panel, out = sys.argv[1:4]
packed = {"story": pack(story), "panel": pack(panel)}
text = json.dumps(packed, ensure_ascii=False, separators=(",", ":"))
open(out, "w").write("window.TAPE=" + text + ";\n")
print(out, len(text) // 1024, "KB,", len(packed["story"]["frames"]), "story frames,", len(packed["story"]["rows"]), "unique rows")
