//! Manifest binding and deterministic ordering for the V1 boot index.
use anyhow::{Context, Result, ensure};
use mnu_abi::{boot_extensions as index, cext};
use object::{Object, ObjectSection};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
pub struct Manifest {
    cext: Metadata,
    load: Load,
    provides: Interfaces,
    requires: Interfaces,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    version: u16,
    abi: u16,
    entry: String,
}

#[derive(Deserialize)]
struct Load {
    stage: String,
    required: bool,
}

#[derive(Deserialize)]
struct Interfaces {
    interfaces: Vec<String>,
}

impl Interfaces {
    fn ids(&self) -> Result<Vec<u64>> {
        ensure!(
            self.interfaces.len() <= cext::MAX_INTERFACES,
            "too many interfaces"
        );
        self.interfaces
            .iter()
            .map(|name| {
                ensure!(
                    (1..=cext::MAX_NAME).contains(&name.len())
                        && name.bytes().all(|b| b.is_ascii_graphic()),
                    "invalid interface {name:?}"
                );
                let digest = Sha256::digest(name.as_bytes());
                Ok(u64::from_le_bytes(digest[..8].try_into().unwrap()))
            })
            .collect()
    }
}

pub fn read_image(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path).with_context(|| path.display().to_string())?;
    ensure!(file.metadata()?.is_file(), "expected a file");
    let mut bytes = Vec::new();
    file.take(index::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= index::MAX_BYTES,
        "image exceeds the boot limit"
    );
    Ok(bytes)
}

/// Legacy V1 images carry their declaration only in the bundle.
pub fn embedded_manifest(elf: &[u8]) -> Result<Option<&str>> {
    // The V1 package header has a variable length. The ELF can start on any byte.
    let image = object::read::elf::ElfFile64::<object::LittleEndian>::parse(elf)?;
    let mut declarations = image
        .sections()
        .filter(|section| section.name() == Ok(".cext.manifest"));
    let Some(section) = declarations.next() else {
        return Ok(None);
    };
    ensure!(
        declarations.next().is_none(),
        "duplicate service declaration"
    );
    Ok(Some(std::str::from_utf8(section.data()?)?))
}

pub fn verify_declaration(elf: &[u8], text: &str) -> Result<()> {
    if let Some(declaration) = embedded_manifest(elf)? {
        ensure!(
            declaration == text,
            "manifest differs from service declaration"
        );
    }
    Ok(())
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Self = toml::from_str(text)?;
        ensure!(manifest.cext.abi == cext::ABI, "unsupported CEXT ABI");
        ensure!(
            !manifest.load.stage.is_empty() && !manifest.cext.entry.is_empty(),
            "missing stage or entry"
        );
        Ok(manifest)
    }

    pub fn check_transport(&self) -> Result<()> {
        ensure!(
            self.cext.entry == "entry.mcx" && self.load.stage == "boot",
            "expected a boot transport with entry.mcx"
        );
        Ok(())
    }

    pub fn encode(&self, elf: &[u8]) -> Result<Vec<u8>> {
        let provides = self.provides.ids()?;
        let requires = self.requires.ids()?;
        ensure!(
            !requires.iter().any(|id| provides.contains(id)),
            "self dependency"
        );
        let name = self.cext.name.as_bytes();
        ensure!(name.len() <= cext::MAX_NAME, "CEXT name too long");
        let len = 32 + name.len() + 8 * (provides.len() + requires.len()) + elf.len();
        ensure!(len <= index::MAX_BYTES, "package too large");
        let mut bytes = Vec::with_capacity(len);
        bytes.extend(cext::PACKAGE_MAGIC);
        for word in [
            cext::ABI,
            self.cext.version,
            name.len() as u16,
            provides.len() as u16,
            requires.len() as u16,
            0,
        ] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend((elf.len() as u64).to_le_bytes());
        bytes.extend([0; 8]);
        bytes.extend(name);
        for id in provides.into_iter().chain(requires) {
            bytes.extend(id.to_le_bytes());
        }
        bytes.extend(elf);
        cext::Package::parse(&bytes).context("invalid V1 package")?;
        Ok(bytes)
    }
}

struct Module {
    provides: Vec<u64>,
    requires: Vec<u64>,
    required: bool,
    bytes: Vec<u8>,
}

fn inside(root: &Path, path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    ensure!(path.starts_with(root), "path outside extension stage");
    Ok(path)
}

fn load(root: &Path, bundle: &Path) -> Result<Option<Module>> {
    inside(root, bundle)?;
    let path = inside(root, &bundle.join("manifest.toml"))?;
    let text = fs::read_to_string(path)?;
    let manifest = Manifest::parse(&text)?;
    if manifest.load.stage != "boot" {
        // A changed stage or entry must not silently remove a required
        // service from a mixed index. Legacy runtime bundles may omit it.
        let entry = bundle.join("entry.mcx");
        if entry.try_exists()? {
            let bytes = read_image(&inside(root, &entry)?)?;
            if let Some(package) = cext::Package::parse(&bytes) {
                verify_declaration(package.elf, &text)?;
            }
        }
        return Ok(None);
    }
    let entry = &manifest.cext.entry;
    let path = if entry.starts_with('/') {
        root.join(entry.trim_start_matches('/'))
    } else {
        bundle.join(entry)
    };
    let bytes = read_image(&inside(root, &path)?)?;
    let package = cext::Package::parse(&bytes).context("invalid V1 package")?;
    verify_declaration(package.elf, &text)?;
    let provides = manifest.provides.ids()?;
    let named = format!("{}{}.v1", cext::NAMED_TRANSPORT_PREFIX, package.name);
    let mut transports = 0;
    for (name, id) in manifest.provides.interfaces.iter().zip(&provides) {
        if name.starts_with(cext::NAMED_TRANSPORT_PREFIX) {
            ensure!(
                name == &named && provides.len() == 1,
                "invalid named transport"
            );
        }
        if *id == cext::BOOT_TRANSPORT || cext::DEVICE_TRANSPORTS.contains(id) {
            transports += 1;
        }
    }
    ensure!(transports <= 1, "multiple transports on one channel");
    let requires = manifest.requires.ids()?;
    ensure!(
        package.name == manifest.cext.name
            && package.version == manifest.cext.version
            && package.provides.iter().eq(provides.iter().copied())
            && package.requires.iter().eq(requires.iter().copied()),
        "package differs from manifest"
    );
    Ok(Some(Module {
        provides,
        requires,
        required: manifest.load.required,
        bytes,
    }))
}

pub fn boot_index(stage: &Path) -> Result<Vec<u8>> {
    let root = stage.canonicalize()?;
    let mut paths = fs::read_dir(&root)?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    let mut pending = Vec::new();
    let mut size = index::HEADER_LEN;
    for path in paths
        .iter()
        .filter(|p| p.extension().is_some_and(|ext| ext == "cext"))
    {
        let Some(module) = load(&root, path).with_context(|| path.display().to_string())? else {
            continue;
        };
        size += index::ENTRY_LEN + module.bytes.len();
        ensure!(
            pending.len() < index::MAX_ENTRIES && size <= index::MAX_BYTES,
            "boot index exceeds limit"
        );
        pending.push(module);
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::with_capacity(size);
    bytes.extend(index::MAGIC);
    bytes.extend(index::VERSION.to_le_bytes());
    bytes.extend((index::ENTRY_LEN as u32).to_le_bytes());
    bytes.extend((pending.len() as u64).to_le_bytes());
    let mut offset = index::HEADER_LEN + pending.len() * index::ENTRY_LEN;
    let mut available = BTreeSet::new();
    let mut ordered = Vec::new();
    while !pending.is_empty() {
        // Resolve a whole layer before making its providers visible.
        let (ready, rest): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .partition(|module| module.requires.iter().all(|id| available.contains(id)));
        ensure!(
            !ready.is_empty(),
            "missing or circular interface dependency"
        );
        for module in ready {
            bytes.extend((offset as u64).to_le_bytes());
            bytes.extend((module.bytes.len() as u64).to_le_bytes());
            bytes.extend(index::ABI.to_le_bytes());
            bytes.extend(u32::from(module.required).to_le_bytes());
            offset += module.bytes.len();
            available.extend(module.provides);
            ordered.push(module.bytes);
        }
        pending = rest;
    }
    for package in ordered {
        bytes.extend(package);
    }
    index::decode(&bytes)
        .and_then(|modules| modules.validate())
        .map_err(|error| anyhow::anyhow!("invalid boot index: {error:?}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_numbered_interfaces_match_the_v1_host() {
        assert_eq!(
            mnu_abi::domain::DEVICE_SLOTS as usize,
            cext::DEVICE_TRANSPORTS.len()
        );
        let mut ids = BTreeSet::new();
        for (slot, id) in cext::DEVICE_TRANSPORTS.iter().enumerate() {
            let name = format!("org.mochios.transport.device{slot}.v1");
            let interface = Interfaces {
                interfaces: vec![name],
            };
            assert_eq!(interface.ids().unwrap(), [*id]);
            assert!(ids.insert(*id));
        }
    }
}
