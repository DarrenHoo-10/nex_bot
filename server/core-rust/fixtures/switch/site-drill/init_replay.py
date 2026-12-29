"""Exercise core-switch init on three independent, preinstalled synthetic roots.
Run in separate namespaces. Never remove or replace a journal to make a retry pass.
"""
from matrix import Trace, Target, command, state
from routes import assert_installation


def initialize(root, side):
    assert_installation(root)
    if (root/'control/handoff.db').exists() or (root/'control/switch.lock').exists():
        raise ValueError('fresh drill installation required')
    target=Target(0,'journal',side) if side else None
    trace=Trace(['journal'],target)
    seen=[]
    def record(event, snapshot):
        seen.append((event, snapshot is not None))
    args=['init','--scope','first-cut']
    first=command(root,args,trace,record,60)
    if first!=(86 if target else 0):
        raise RuntimeError('startup refused or missed the boundary')
    saved=state(root)
    if target:
        repeated=command(root,args,trace,record,60)
        if repeated!=0:
            raise RuntimeError(f'init {side} retry returned {repeated}, saved={saved is not None}')
    final=state(root)
    if not final or (saved and saved!=final):
        raise RuntimeError('initial state lost or replaced')
    return seen
