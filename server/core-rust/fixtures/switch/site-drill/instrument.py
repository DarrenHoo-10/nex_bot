"""Enable boundary notifications in a fresh, isolated WSL source copy."""
from pathlib import Path
import os
import re
import shutil
import sys


def instrument(root):
    if (sys.platform != "linux" or os.getuid()==0 or not root.name.startswith('nex-drill-')
            or (root / '.isolated').read_bytes() != b'synthetic'
            or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077):
        raise ValueError('private, non-root drill required')
    crate = root/'server/core-rust/crates/core-admin'
    source = crate/'src/switch'
    changes = {}
    for path in [crate/'Cargo.toml', source/'mod.rs', source/'engine.rs',source/'journal.rs',source/'point.rs']:
        if (path.resolve() != path or not path.is_relative_to(root)
                or (path.exists() and path.stat().st_nlink != 1)):
            raise ValueError('use an unlinked source copy')
    if (root/'.git').exists() or (source/'point.rs').exists():
        raise ValueError('only an unmodified archive can be instrumented')
    for name,kind in [('engine','action'),('journal','journal')]:
        path=source/(name+'.rs')
        text=path.read_text()
        sides=iter(['before','after'])
        def add(match):
            mark=kind+'.'+next(sides)
            return match[0]+'\n        #[cfg(feature="isolated-site-drill")]\n        point::point("'+mark+'");'
        pattern=r'#\[cfg\(test\)\]\s*drill::point\(\);'
        if len(re.findall(pattern,text))!=2:
            raise ValueError('controller boundary changed, review before testing')
        changes[path]=re.sub(pattern,add,text)
    module=source/'mod.rs'
    changes[module]=module.read_text()+'\n#[cfg(all(target_os="linux",feature="isolated-site-drill"))]\nmod point;\n'
    manifest=crate/'Cargo.toml'
    if '[features]' in manifest.read_text():
        raise ValueError('review existing features')
    changes[manifest]=manifest.read_text()+'\n[features]\nisolated-site-drill=[]\n'
    shutil.copyfile(Path(__file__).with_name("point.rs"),source/'point.rs')
    site=crate/'src/site'
    if (site/'mod.rs').resolve()!=site/'mod.rs' or (site/'timeout_fixture.rs').exists():
        raise ValueError('unexpected site source')
    shutil.copyfile(Path(__file__).with_name("timeout.rs"),site/'timeout_fixture.rs')
    changes[site/'mod.rs']=(site/'mod.rs').read_text()+'\n#[cfg(all(test,target_os="linux",feature="isolated-site-drill"))]\nmod timeout_fixture;\n'
    for path,text in changes.items():
        path.write_text(text)


if __name__=="__main__":
    if sys.argv[1:] not in ([], ["--wsl"]):
        raise SystemExit("usage: instrument.py [--wsl]")
    root = Path.cwd().resolve(strict=True)
    instrument(root)
    if sys.argv[1:]:
        from wsl_overlay import overlay
        from wsl_site import render
        overlay(root)
        render(root)
