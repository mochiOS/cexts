use crate::package::{Manifest, read_image};
use anyhow::{Context, Result, ensure};
use mnu_abi::cext;
use object::read::elf::{ElfFile64, ProgramHeader};
use object::{Architecture, Object, ObjectKind, ObjectSymbol, RelocationFlags, SymbolKind, elf};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET: &str = "x86_64-unknown-none";
const FLAGS: &str = "-C relocation-model=pic -C link-arg=-pie -C link-arg=--no-dynamic-linker \
    -C link-arg=--export-dynamic-symbol=mcx_entry_v1 -C link-arg=--entry=mcx_entry_v1 \
    -C link-arg=-z -C link-arg=separate-code";

fn sdk() -> Result<PathBuf> {
    let mut root = env::current_exe()?;
    root.pop();
    if root.join("toolchain").is_file() {
        return Ok(root.canonicalize()?);
    }
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn toolchain(root: &Path) -> Result<String> {
    if root.join("toolchain").is_file() {
        return Ok(fs::read_to_string(root.join("toolchain"))?
            .trim()
            .to_owned());
    }
    let config = fs::read_to_string(root.join("../.config"))?;
    let name = config
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("KERNEL_RUST_TOOLCHAIN="))
        .context("missing KERNEL_RUST_TOOLCHAIN")?;
    Ok(name.trim_matches('"').to_owned())
}

pub fn export(output: &Path) -> Result<()> {
    let root = sdk()?;
    fs::create_dir_all(output)?;
    ensure!(
        output.canonicalize()? != root,
        "choose a separate SDK directory"
    );
    let copy = |path: &str| -> Result<()> {
        let target = output.join(path);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(root.join(path), target)?;
        Ok(())
    };
    for item in [
        "readme.md",
        "license",
        "docs/guide.md",
        "crates/cext-sdk/Cargo.toml",
        "crates/cext-sdk/src/lib.rs",
        "crates/cext-sdk/src/tests.rs",
        "crates/cext-sdk/src/testing.rs",
        "crates/cext-sdk/tests/host.rs",
        "crates/cext-sdk/src/service.rs",
        "crates/cext-macros/Cargo.toml",
        "crates/cext-macros/src/lib.rs",
        "crates/protected/src/guest.rs",
        "examples/deck/Cargo.toml",
        "examples/deck/src/main.rs",
        "examples/deck/src/lib.rs",
        "examples/deck/domain.ld",
        "crates/cext-macros/src/protected.rs",
        "crates/protected/Cargo.toml",
        "crates/protected/src/lib.rs",
        "crates/protected/src/client.rs",
        "crates/protected/src/protocol.rs",
        "crates/protected/src/domain.rs",
        "crates/protected/src/memory.rs",
        "crates/protected/src/wire.rs",
        "crates/protected/tests/deck.rs",
    ] {
        copy(item)?;
    }
    for example in ["echo", "readonly"] {
        for name in ["Cargo.toml", "src/main.rs"] {
            copy(&format!("examples/{example}/{name}"))?;
        }
    }
    fs::write(output.join("toolchain"), format!("{}\n", toolchain(&root)?))?;
    let mut workspace: toml::Value = fs::read_to_string(root.join("Cargo.toml"))?.parse()?;
    workspace["workspace"]["members"]
        .as_array_mut()
        .context("workspace members")?
        .retain(|item| !matches!(item.as_str(), Some("modules/virtqueue" | "tools/cext")));
    fs::write(output.join("Cargo.toml"), toml::to_string(&workspace)?)?;

    // Export the two ABI modules without a dependency on the OS checkout.
    if root.join("toolchain").is_file() {
        for item in ["crates/cext-abi/Cargo.toml", "lib.rs", "v1.rs", "domain.rs"] {
            copy(item)?;
        }
    } else {
        let abi = output.join("crates/cext-abi");
        fs::create_dir_all(&abi)?;
        let mut cargo: toml::Value =
            fs::read_to_string(root.join("crates/cext-abi/Cargo.toml"))?.parse()?;
        cargo
            .as_table_mut()
            .context("ABI manifest")?
            .remove("dependencies");
        cargo["lib"]["path"] = "../../lib.rs".into();
        fs::write(abi.join("Cargo.toml"), toml::to_string(&cargo)?)?;
        fs::write(
            output.join("lib.rs"),
            "#![no_std]\npub mod v1;\npub mod domain;\n",
        )?;
        let definitions = root.join("../core/crates/abi/src");
        fs::copy(definitions.join("cext.rs"), output.join("v1.rs"))?;
        fs::copy(definitions.join("domain.rs"), output.join("domain.rs"))?;
    }
    fs::copy(
        env::current_exe()?,
        output.join(format!("cext{}", env::consts::EXE_SUFFIX)),
    )?;
    Ok(())
}

fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let common = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    // A relative path cannot cross Windows drive letters or UNC shares.
    if common == 0 {
        return to.to_owned();
    }
    let mut path: PathBuf = from.components().skip(common).map(|_| "..").collect();
    path.extend(to.components().skip(common));
    path
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn create(project: &Path, slot: Option<usize>) -> Result<()> {
    ensure!(
        slot.is_none_or(|index| index < cext::DEVICE_TRANSPORTS.len()),
        "device slot out of range"
    );
    let name = project
        .file_name()
        .and_then(|s| s.to_str())
        .context("missing project name")?;
    ensure!(
        valid_name(name)
            && name.as_bytes()[0].is_ascii_lowercase()
            && !name.bytes().any(|b| b.is_ascii_uppercase()),
        "use a lowercase Cargo package name"
    );
    ensure!(name != "cext", "cext is the SDK crate name");
    #[cfg(windows)]
    ensure!(!reserved_name(name), "reserved Windows device name");
    let root = sdk()?;
    let template = root.join("examples/echo");
    fs::create_dir_all(project.parent().context("missing project directory")?)?;
    fs::create_dir(project).with_context(|| format!("create {}", project.display()))?;
    let dependency = relative_path(&project.canonicalize()?, &root.join("crates/cext-sdk"));
    let mut cargo: toml::Value = fs::read_to_string(template.join("Cargo.toml"))?.parse()?;
    cargo["package"]["name"] = name.into();
    cargo["bin"][0]["name"] = name.into();
    cargo["dependencies"]["cext"]["path"] = dependency.to_str().context("non-UTF8 path")?.into();
    let cargo = format!(
        "{}\n[workspace]\n\n[profile.release]\npanic = \"abort\"\n",
        toml::to_string_pretty(&cargo)?
    );
    fs::write(project.join("Cargo.toml"), cargo)?;
    fs::create_dir(project.join("src"))?;
    let slot = slot
        .map(|value| format!(", slot = {value}"))
        .unwrap_or_default();
    let source = include_str!("template.rs.in")
        .replace("$id", &format!("org.example.{name}"))
        .replace("$slot", &slot);
    fs::write(project.join("src/main.rs"), source)?;
    Ok(())
}

fn check_elf(bytes: &[u8]) -> Result<()> {
    let image = ElfFile64::<object::LittleEndian>::parse(bytes)?;
    ensure!(
        image.is_little_endian()
            && image.architecture() == Architecture::X86_64
            && image.kind() == ObjectKind::Dynamic,
        "expected an x86_64 PIE"
    );
    let mut entries = image
        .dynamic_symbols()
        .filter(|s| s.name() == Ok(cext::ENTRY_SYMBOL));
    let entry = entries.next().context("missing mcx_entry_v1")?;
    ensure!(
        entries.next().is_none()
            && entry.kind() == SymbolKind::Text
            && entry.is_global()
            && !entry.is_weak()
            && !entry.is_undefined()
            && entry.address() != 0
            && entry.address() == image.entry(),
        "invalid mcx_entry_v1"
    );
    ensure!(
        image
            .elf_program_headers()
            .iter()
            .all(|h| h.p_type(image.endian()) != elf::PT_INTERP),
        "unexpected ELF interpreter"
    );
    for (_, relocation) in image.dynamic_relocations().into_iter().flatten() {
        ensure!(
            matches!(
                relocation.flags(),
                RelocationFlags::Elf {
                    r_type: elf::R_X86_64_RELATIVE
                }
            ),
            "only relative relocations are supported"
        );
    }
    Ok(())
}

fn binary(project: &Path) -> Result<String> {
    let package: toml::Value = fs::read_to_string(project.join("Cargo.toml"))?.parse()?;
    package
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .filter(|s| valid_name(s))
        .map(str::to_owned)
        .context("invalid Cargo package name")
}

fn cargo() -> Result<Command> {
    let mut command = Command::new("rustup");
    command.args(["run", &toolchain(&sdk()?)?, "cargo"]);
    Ok(command)
}

pub fn test(project: &Path, filter: Option<&str>) -> Result<()> {
    use std::io::Write;
    use std::process::Stdio;

    let name = binary(project)?;
    let result = cargo()?
        .args(["test", "--manifest-path"])
        .arg(project.join("Cargo.toml"))
        .args([
            "--target",
            "host-tuple",
            "--bin",
            &name,
            "--features",
            "cext/host-test",
        ])
        .args(["--", "--color", "never"])
        .args(filter)
        .stderr(Stdio::inherit())
        .output()?;
    std::io::stdout().write_all(&result.stdout)?;
    ensure!(result.status.success(), "host tests failed for {name}");
    ensure!(
        String::from_utf8_lossy(&result.stdout)
            .lines()
            .any(|line| line.starts_with("test result: ok. ")
                && !line.starts_with("test result: ok. 0 passed;")),
        "no tests ran for {name}, check the filter and #[cext::test] declarations"
    );
    Ok(())
}

pub fn build(project: &Path, output: &Path) -> Result<()> {
    let name = binary(project)?;
    let target = output.join("target");
    let status = cargo()?
        .args(["build", "--release", "--manifest-path"])
        .arg(project.join("Cargo.toml"))
        .args(["--target", TARGET, "--target-dir"])
        .arg(&target)
        .args(["-Z", "build-std=core,compiler_builtins", "--bin", &name])
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("RUSTFLAGS", FLAGS)
        .status()?;
    ensure!(status.success(), "could not build {name}");
    let elf = read_image(&target.join(TARGET).join("release").join(&name))?;
    check_elf(&elf)?;
    let source = project.join("manifest.toml");
    let text = match crate::package::embedded_manifest(&elf)? {
        Some(text) => {
            ensure!(
                !source.try_exists()?,
                "service already declares its manifest, remove {}",
                source.display()
            );
            text.to_owned()
        }
        None => fs::read_to_string(&source)
            .with_context(|| format!("missing service declaration or {}", source.display()))?,
    };
    let manifest = Manifest::parse(&text)?;
    manifest.check_transport()?;
    let entry = manifest.encode(&elf)?;
    let bundle = output.join(format!("{name}.cext"));
    fs::create_dir_all(&bundle)?;
    for (file, bytes) in [
        ("entry.mcx", entry.as_slice()),
        ("manifest.toml", text.as_bytes()),
    ] {
        let temp = target.join(format!("{name}-{file}-{}", std::process::id()));
        fs::write(&temp, bytes)?;
        fs::rename(temp, bundle.join(file))?;
    }
    println!("{}", bundle.display());
    Ok(())
}

#[cfg(windows)]
fn reserved_name(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || matches!(
            name.as_bytes(),
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_moves_with_the_sdk() {
        let root = env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(
            relative_path(&root.join("my projects/sensor"), &root.join("SDK/crates")),
            Path::new("../../SDK/crates")
        );
    }

    #[cfg(windows)]
    #[test]
    fn another_volume_requires_an_absolute_dependency() {
        let project = Path::new(r"\\?\D:\projects\sensor");
        for sdk in [r"\\?\C:\Program Files\cext", r"\\?\UNC\server\share\cext"] {
            assert_eq!(relative_path(project, Path::new(sdk)), Path::new(sdk));
        }
    }
}
