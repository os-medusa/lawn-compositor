#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Require configure/ack, attached layer SHM commit, exact frame completion.
Uses the same object-reuse and queue ordering rules as ci/vm-client-trace.py.
"""
import argparse
from pathlib import Path
import re
import unittest

OID=r"[@#]"
GET_LAYER=re.compile(r"zwlr_layer_shell_v1"+OID+r"\d+\.get_layer_surface\(new id zwlr_layer_surface_v1"+OID+r"(\d+), wl_surface"+OID+r"(\d+),")
CONFIGURE=re.compile(r"zwlr_layer_surface_v1"+OID+r"(\d+)\.configure\((\d+),")
ACK=re.compile(r"zwlr_layer_surface_v1"+OID+r"(\d+)\.ack_configure\((\d+)\)")
FRAME=re.compile(r"wl_surface"+OID+r"(\d+)\.frame\(new id wl_callback"+OID+r"(\d+)\)")
ATTACH=re.compile(r"wl_surface"+OID+r"(\d+)\.attach\(([^,]+),")
BUFFER=re.compile(r"wl_buffer"+OID+r"\d+")
COMMIT=re.compile(r"wl_surface"+OID+r"(\d+)\.commit\(\)")
# libwayland has no separating space between object class and ID.
NEW=re.compile(r"new id [^\s,()]+?"+OID+r"(\d+)")
DONE=re.compile(r"wl_callback"+OID+r"(\d+)\.done\(")

def qualifies(lines,stats):
    stats.update(layer=0,configure=0,ack=0,attach=0,frame=0,done=0,matched_done=0)
    roles={}; serials={}; configured=set(); pending_attach={}; mapped=set(); requested={}; committed={}
    for line in lines:
        if re.search(r"(?:^|\s)->\s",line):
            for new in NEW.finditer(line):
                n=new[1];requested.pop(n,None);committed.pop(n,None);pending_attach.pop(n,None);mapped.discard(n);configured.discard(n);serials.pop(n,None)
                roles={role:surface for role,surface in roles.items() if role!=n and surface!=n}
            if match:=GET_LAYER.search(line):
                roles[match[1]]=match[2];stats["layer"]+=1
            if match:=ACK.search(line):
                role,serial=match.groups()
                if role in roles and serials.get(role)==serial:
                    configured.add(roles[role]);stats["ack"]+=1
            if match:=FRAME.search(line):
                requested[match[2]]=match[1];stats["frame"]+=1
            if match:=ATTACH.search(line):
                pending_attach[match[1]]=BUFFER.fullmatch(match[2]) is not None
                if pending_attach[match[1]]:stats["attach"]+=1
            if match:=COMMIT.search(line):
                surface=match[1]
                if surface in pending_attach:
                    if pending_attach.pop(surface):mapped.add(surface)
                    else:mapped.discard(surface)
                for cb,target in list(requested.items()):
                    if target==surface:
                        del requested[cb]
                        if surface in configured and surface in mapped:
                            committed[cb]=surface
            continue
        if match:=CONFIGURE.search(line):
            if match[1] in roles:
                serials[match[1]]=match[2];stats["configure"]+=1
        if match:=DONE.search(line):
            stats["done"]+=1;requested.pop(match[1],None)
            if committed.pop(match[1],None) is not None:
                stats["matched_done"]+=1;return True
        # Do not discard pending callback for delete_id: display queue may
        # receive it before default queue callback.done.
    return False

class Contract(unittest.TestCase):
    trace=[
       " -> zwlr_layer_shell_v1#4.get_layer_surface(new id zwlr_layer_surface_v1#7, wl_surface#6, wl_output#5, 2, \"x\")",
       " zwlr_layer_surface_v1#7.configure(10, 64, 48)",
       " -> zwlr_layer_surface_v1#7.ack_configure(10)",
       " -> wl_surface#6.frame(new id wl_callback#13)",
       " -> wl_surface#6.attach(wl_buffer#12, 0, 0)",
       " -> wl_surface#6.commit()",
       " wl_display#1.delete_id(13)",
       " wl_callback#13.done(11)",
    ]
    def test_real_order_and_delete_before_done(self):self.assertTrue(qualifies(self.trace,{}))
    def test_must_ack_configure(self):self.assertFalse(qualifies(self.trace[:2]+self.trace[3:],{}))
    def test_wrong_surface(self):self.assertFalse(qualifies([x.replace("wl_surface#6.attach","wl_surface#9.attach") for x in self.trace],{}))
    def test_sync_reuse_is_not_frame(self):self.assertFalse(qualifies(self.trace[:-1]+[" -> wl_display#1.sync(new id wl_callback#13)",self.trace[-1]],{}))
    def test_must_attach_commit(self):self.assertFalse(qualifies(self.trace[:5]+self.trace[6:],{}))

def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("trace",type=Path,nargs="?");p.add_argument("--self-test",action="store_true")
    a=p.parse_args()
    if a.self_test:
        r=unittest.TextTestRunner().run(unittest.defaultTestLoader.loadTestsFromTestCase(Contract))
        raise SystemExit(0 if r.wasSuccessful() else 1)
    if not a.trace:raise SystemExit("trace path required")
    if a.trace.stat().st_size>16*1024*1024:raise SystemExit("trace exceeds bound")
    stats={}
    with a.trace.open(errors="strict") as f:
        result=qualifies(f,stats)
    print("LAYER_TRACE", "PASS" if result else "FAIL",stats)
    raise SystemExit(0 if result else 1)
if __name__=="__main__":main()
