"""Local x86_64 Windows preview. Run from the runtime checkout with a user-data output directory."""
import datetime, hashlib, json, re, subprocess, sys, zipfile
from pathlib import Path

out, clang, qemu, source, util, kit, service = map(Path, sys.argv[1:])
out.mkdir(parents=True, exist_ok=True)
def sha(data):
    return hashlib.sha256(data).hexdigest()

def head(path):
    return subprocess.check_output(['git','-C',path,'rev-parse','HEAD'], text=True).strip()

def sources(z, root, prefix):
    paths = subprocess.check_output(['git','-C',root,'ls-files','-z']).decode().split('\0')
    if prefix == 'vgpu':
        paths.extend(['crates/reims-ctl/src/opencore/trackpad.rs','scripts/package-hardware-preview.py'])
    for p in sorted(set(paths)):
        f = root / p
        if f.is_file():
            z.write(f, prefix+'/'+p)

src = 'hardware-source.zip'
def write_sources():
    with zipfile.ZipFile(out/'sources.tmp','w',zipfile.ZIP_DEFLATED,compresslevel=1) as z:
        sources(z,Path('.'),'vgpu')
        sources(z,source,'vgpu/vendor/qemu')
        sources(z,util,'util')
        z.write(kit/'ReimsTrackpad-mac-verify.zip','trackpad-source.zip')
        for f in service.glob('*'):
            if f.is_file():
                z.write(f,'service/'+f.name)
    (out/'sources.tmp').replace(out/src)
write_sources()
print('sources ready', flush=True)
files = {}
def pe(p, folder):
    name = folder+'/'+p.name
    if name in files:
        return
    files[name] = p
    info = subprocess.check_output([clang/'llvm-objdump.exe','-p',p]).decode(errors='replace')
    for lib in re.findall(r'DLL Name: (\S+)',info):
        if (clang/lib).is_file():
            pe(clang/lib,folder)

for exe in ['qemu-system-x86_64.exe','qemu-img.exe','reims-vgpu-compile.exe']:
    pe(qemu/exe,'qemu/bin')
pe(Path('target/dist-vulkan/lib/libreims_vgpu.dll'),'qemu/bin')
pe(util/'target/release/reims-util.exe','bin')
pe(Path('crates/reims-ctl/target/release/reims-ctl.exe'),'bin')
bios=source/'pc-bios'
for f in [*bios.glob('*.bin'),*bios.glob('*.rom'),*bios.glob('keymaps/*')]:
    if f.is_file():
        # The standalone CLANG64 build has CONFIG_QEMU_DATADIR=<prefix>/share/.
        files['qemu/share/'+f.relative_to(bios).as_posix()]=f
mac=kit/'mac-binaries.zip'
if sha(mac.read_bytes())!='ac68670f9b616cc80663a48a6ab2a8ffbca0d209e7accbeb343bf671dfff580f':
    raise ValueError('unexpected mac build')
with zipfile.ZipFile(mac) as m:
    for f in m.namelist():
        if not f.endswith('/'):
            files['trackpad/'+f]=m.read(f)
for f in ['run.sh','session.sh','org.reims-go.touch.plist']:
    files['trackpad/'+f]=service/f
files['qemu/COPYING']=source/'COPYING'
caps=json.loads(Path('reims-go-runtime.json').read_text())['capabilities']
caps.remove('bundled-wire2-rollback-v1')
hashes={}
total=0
archive=out/'hardware-runtime.zip'
with zipfile.ZipFile(out/'runtime.tmp','w',zipfile.ZIP_DEFLATED,compresslevel=2) as z:
    for name,f in sorted(files.items()):
        if name.endswith('.exe') or name.endswith('libreims_vgpu.dll'):
            tmp=out/'strip.tmp'
            subprocess.run([clang/'llvm-strip.exe','-o',tmp,f],check=True)
            data=tmp.read_bytes()
            tmp.unlink()
        else:
            data=f if isinstance(f,bytes) else f.read_bytes()
        hashes[name]=sha(data)
        total+=len(data)
        z.writestr(name,data)
    manifest=dict(schema_version=2,name='Reims Hardware Preview',platform='windows-x86_64',
        upstream_repo='https://github.com/huajidawang666/reims-vgpu',full_commit=head('.'),
        commit=head('.')[:8]+'-'+sha(json.dumps(hashes).encode())[:8],qemu_version='11.1.90',
        built_at=datetime.datetime.now(datetime.timezone.utc).isoformat(),file_count=len(files),
        raw_bytes=total,dll_count=sum(n.endswith('.dll') for n in files),sha256=hashes,
        vendor_qemu_commit=head(source),util_commit=head(util),channel='alpha',source_package=src,
        origin='third-party',license='GPL-2.0 and component licenses',publisher='Local preview',
        kind='reims-vgpu',runtime_api='1.0.0',capabilities=caps,
        patches=[dict(name='local-trackpad',target='reims-vgpu',sha256=sha(Path('crates/reims-ctl/src/opencore/trackpad.rs').read_bytes()))])
    z.writestr('manifest.json',json.dumps(manifest,indent=2))
(out/'runtime.tmp').replace(archive)
digest=sha(archive.read_bytes())
(out/'hardware-runtime.zip.sha256').write_text(digest+'  '+archive.name+'\n')
print(manifest['commit'],len(files),total,digest)
