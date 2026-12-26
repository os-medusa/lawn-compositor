#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Strict independent comparison of mandatory dual-production visual frames.
import hashlib,json,pathlib,sys
root=pathlib.Path(sys.argv[1])
rows=[]
for name,w,h in [
    ("reflective-shaped-glass",64,48),
    ("fractional-crop-turn2",96,72),
    ("fractional-crop-turn3",72,96),
    ("fractional-outline",96,72),
    ("joined-frost-items",64,48),
]:
    files=[root/f"gles-visual-{name}.rgba",root/f"vulkan-visual-{name}.rgba",root/f"gles-baseline-visual-{name}.rgba"]
    row={"name":name,"width":w,"height":h}
    missing=[f.name for f in files if not f.is_file()]
    if missing:
        row.update(missing=missing,pass_=False)
    else:
        source,actual,baseline=map(pathlib.Path.read_bytes,files)
        sizes=[len(source),len(actual),len(baseline)]
        row["bytes"]=sizes
        row["sha256"]=[hashlib.sha256(x).hexdigest() for x in (source,actual,baseline)]
        if sizes==[w*h*4]*3:
            delta=[abs(a-b) for a,b in zip(source,actual)]
            changed=sum(source[i:i+4]!=baseline[i:i+4] for i in range(0,len(source),4))
            row.update(max_delta=max(delta),channels_gt1=sum(d>1 for d in delta),source_changed_pixels=changed,pass_=max(delta)<=1 and changed>40)
        else:
            row["pass_"]=False
    rows.append(row)
report={"frames":rows,"pass":all(r["pass_"] for r in rows)}
data=json.dumps(report,indent=2,sort_keys=True)
pathlib.Path(sys.argv[2]).write_text(data+"\n")
print(data)
sys.exit(0 if report["pass"] else 1)
