//! Build an opt-in, disposable boot image. Never edit the registered image or VM settings.
use super::{Disk, ImageFormat, Vm, esp};
use anyhow::{Context, Result, ensure};
use plist::{Dictionary, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};

const FILES: &[(&str, &str)] = &[
    (
        "ReimsTrackpad.kext/Contents/MacOS/ReimsTrackpad",
        "b8998f7a675bf7a0587c2db9e30d2bccf771ef52643a06791ac53b195bd93497",
    ),
    (
        "ReimsTrackpad.kext/Contents/PlugIns/VoodooInput.kext/Contents/MacOS/VoodooInput",
        "ad680276d4bcdead1c16bd6c634ea375fb8cb7dda60b6d67a37bd3ca5792197c",
    ),
    (
        "ReimsTrackpad.kext/Contents/PlugIns/VoodooInput.kext/Contents/Info.plist",
        "66a8d944d19ff57486d9da702e68a9abdbe14d0d9b8eae2dc74746d6b440af8e",
    ),
    (
        "ReimsTrackpad.kext/Contents/Info.plist",
        "24fa47f308226bd3d34e48e92700f15dc2265a1dd118a0c7db500dd229424a88",
    ),
];

fn amend(config: &[u8]) -> Result<Vec<u8>> {
    let mut doc = Value::from_reader(Cursor::new(config))?;
    let root = doc.as_dictionary_mut().context("OpenCore dictionary")?;
    if let Some(vault) = root
        .get("Misc")
        .and_then(Value::as_dictionary)
        .and_then(|v| v.get("Security"))
        .and_then(Value::as_dictionary)
        .and_then(|v| v.get("Vault"))
    {
        ensure!(
            vault.as_string() == Some("Optional"),
            "OpenCore vault is protected"
        );
    }
    let entries = root
        .get_mut("Kernel")
        .and_then(Value::as_dictionary_mut)
        .and_then(|k| k.get_mut("Add"))
        .and_then(Value::as_array_mut)
        .context("Kernel/Add missing")?;
    for e in entries.iter() {
        let path = e
            .as_dictionary()
            .and_then(|e| e.get("BundlePath"))
            .and_then(Value::as_string)
            .context("invalid Kernel/Add")?
            .to_ascii_lowercase();
        ensure!(
            !path.contains("voodooinput.kext") && !path.contains("reimstrackpad.kext"),
            "an existing trackpad entry must be reviewed first"
        );
    }
    for (bundle, name) in [
        ("ReimsTrackpad.kext", "ReimsTrackpad"),
        (
            "ReimsTrackpad.kext/Contents/PlugIns/VoodooInput.kext",
            "VoodooInput",
        ),
    ] {
        let mut entry = Dictionary::new();
        for (k, v) in [
            ("Arch", "x86_64"),
            ("BundlePath", bundle),
            ("Comment", name),
            ("MinKernel", ""),
            ("MaxKernel", ""),
            ("PlistPath", "Contents/Info.plist"),
        ] {
            entry.insert(k.into(), Value::String(v.into()));
        }
        entry.insert("Enabled".into(), Value::Boolean(true));
        entry.insert(
            "ExecutablePath".into(),
            Value::String(format!("Contents/MacOS/{name}")),
        );
        entries.push(Value::Dictionary(entry));
    }
    let mut out = Vec::new();
    doc.to_writer_xml(&mut out)?;
    Ok(out)
}

fn inject(volume: &mut [u8], files: &[(&str, Vec<u8>)]) -> Result<()> {
    let disk = fatfs::FileSystem::new(Cursor::new(volume), fatfs::FsOptions::new())?;
    {
        let oc = disk.root_dir().open_dir("EFI/OC")?;
        let mut config = oc.open_file("config.plist")?;
        let mut old = Vec::new();
        config.read_to_end(&mut old)?;
        let updated = amend(&old)?;
        let kexts = oc.open_dir("Kexts")?;
        for item in kexts.iter() {
            let name = item?.file_name().to_ascii_lowercase();
            ensure!(
                name != "voodooinput.kext" && name != "reimstrackpad.kext",
                "existing trackpad files"
            );
        }
        for (path, bytes) in files {
            let (parent, _) = path.rsplit_once('/').context("invalid kext path")?;
            let mut prefix = String::new();
            for part in parent.split('/') {
                prefix.push_str(part);
                kexts.create_dir(&prefix)?;
                prefix.push('/');
            }
            let mut f = kexts.create_file(path)?;
            f.write_all(bytes)?;
            f.flush()?;
        }
        drop(config);
        let mut config = oc.open_file("config.plist")?;
        config.truncate()?;
        config.write_all(&updated)?;
        config.flush()?;
    }
    disk.unmount()?;
    Ok(())
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stage(vm: &Vm, assets: &Path) -> Result<PathBuf> {
    let q = vm.config.q35.as_ref().context("requires Intel Q35")?;
    let disk = Disk::open(&vm.path(&q.opencore), q.opencore_format)?;
    let (start, end) = esp(&disk)?;
    ensure!(
        disk.size() <= 512 << 20 && end <= disk.size() && start < end,
        "unexpected OpenCore image size"
    );
    let mut files = Vec::new();
    for &(name, expected) in FILES {
        let bytes = fs::read(assets.join(name))?;
        ensure!(sha256(&bytes) == expected, "bad trackpad component: {name}");
        files.push((name, bytes));
    }
    let mut raw = vec![0; disk.size() as usize];
    disk.read(0, &mut raw)?;
    inject(&mut raw[start as usize..end as usize], &files)?;
    let digest = sha256(&raw);
    let dest = vm.dir.join(format!("OpenCore-touch-{digest}.raw"));
    if dest.try_exists()? {
        ensure!(
            fs::symlink_metadata(&dest)?.is_file() && fs::read(&dest)? == raw,
            "boot copy was modified"
        );
    } else {
        let mut f = fs::File::create_new(&dest)?;
        f.write_all(&raw)?;
        f.sync_all()?;
    }
    Ok(dest)
}

pub(crate) fn boot(vm: &Vm) -> Result<Vm> {
    let exe = std::env::current_exe()?;
    let assets = exe
        .parent()
        .and_then(Path::parent)
        .context("portable runtime root")?
        .join("trackpad");
    let path = stage(vm, &assets)?;
    let mut copy = vm.clone();
    let q = copy.config.q35.as_mut().context("requires Intel Q35")?;
    q.opencore = path;
    q.opencore_format = ImageFormat::Raw;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copy_loads_both_once_and_preserves_existing_entries() -> Result<()> {
        let src = super::super::tests::plist(&super::super::tests::enabled("Lilu.kext"));
        let mut raw = vec![0u8; 40 << 20];
        fatfs::format_volume(Cursor::new(&mut raw[..]), fatfs::FormatVolumeOptions::new())?;
        {
            let fs = fatfs::FileSystem::new(Cursor::new(&mut raw[..]), fatfs::FsOptions::new())?;
            let oc = fs.root_dir().create_dir("EFI")?.create_dir("OC")?;
            oc.create_dir("Kexts")?;
            oc.create_file("config.plist")?.write_all(src.as_bytes())?;
        }
        let files = FILES
            .iter()
            .map(|(p, _)| (*p, vec![12; 2800]))
            .collect::<Vec<_>>();
        inject(&mut raw, &files)?;
        assert!(inject(&mut raw, &files).is_err());
        let fs = fatfs::FileSystem::new(Cursor::new(&mut raw[..]), fatfs::FsOptions::new())?;
        let oc = fs.root_dir().open_dir("EFI/OC")?;
        let mut plist = Vec::new();
        oc.open_file("config.plist")?.read_to_end(&mut plist)?;
        let config = super::super::Config::parse(&plist)?;
        assert_eq!(
            config.loaded_kexts(),
            [
                "Lilu.kext",
                "ReimsTrackpad.kext",
                "ReimsTrackpad.kext/Contents/PlugIns/VoodooInput.kext"
            ]
        );
        for (path, data) in files {
            let mut actual = Vec::new();
            oc.open_file(&format!("Kexts/{path}"))?
                .read_to_end(&mut actual)?;
            assert_eq!(data, actual);
        }
        Ok(())
    }
}
