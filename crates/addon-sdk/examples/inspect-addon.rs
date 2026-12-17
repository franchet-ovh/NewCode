//! Read release metadata without executing a possibly foreign addon binary.
use object::{Architecture, BinaryFormat, Object, ObjectSection};
use serde_json::Value;

fn inspect(data: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    let binary = object::File::parse(data)?;
    let section_name = match binary.format() {
        BinaryFormat::Elf => ".focus_addon",
        BinaryFormat::MachO => "__focus_addon",
        _ => return Err("Unsupported addon executable format".into()),
    };
    let mut sections = binary.sections().filter(|s| s.name() == Ok(section_name));
    let section = sections.next().ok_or("Missing embedded addon metadata")?;
    if sections.next().is_some() || section.size() > 64 * 1024 {
        return Err("Invalid embedded addon metadata section".into());
    }
    let info: Value = serde_json::from_slice(section.data()?)?;
    if info["schema"] != 1 || !info["manifest"].is_object() {
        return Err("Unsupported addon metadata schema".into());
    }
    let (format, architecture) = match info["manifest"]["target"].as_str() {
        Some("x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl") => {
            (BinaryFormat::Elf, Architecture::X86_64)
        }
        Some("aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl") => {
            (BinaryFormat::Elf, Architecture::Aarch64)
        }
        Some("x86_64-apple-darwin") => (BinaryFormat::MachO, Architecture::X86_64),
        Some("aarch64-apple-darwin") => (BinaryFormat::MachO, Architecture::Aarch64),
        _ => return Err("Invalid embedded addon target".into()),
    };
    if binary.format() != format || binary.architecture() != architecture {
        return Err("Embedded addon target does not match the binary".into());
    }
    Ok(info)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("Usage: inspect-addon EXECUTABLE")?;
    if args.next().is_some() {
        return Err("Usage: inspect-addon EXECUTABLE".into());
    }
    println!("{}", inspect(&std::fs::read(path)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::{Endianness, SectionKind, write::Object};

    fn fixture(
        format: BinaryFormat,
        architecture: Architecture,
        target: &str,
        schema: u32,
    ) -> Vec<u8> {
        let mut binary = Object::new(format, architecture, Endianness::Little);
        let (segment, section) = match format {
            BinaryFormat::Elf => (b"".to_vec(), b".focus_addon".to_vec()),
            _ => (b"__DATA".to_vec(), b"__focus_addon".to_vec()),
        };
        let section = binary.add_section(segment, section, SectionKind::Data);
        let info = serde_json::json!({"schema": schema, "manifest": {"target": target}});
        binary.append_section_data(section, info.to_string().as_bytes(), 1);
        binary.write().unwrap()
    }

    #[test]
    fn reads_linux_and_darwin_metadata_without_executing_binaries() {
        for (format, architecture, target) in [
            (
                BinaryFormat::Elf,
                Architecture::X86_64,
                "x86_64-unknown-linux-gnu",
            ),
            (
                BinaryFormat::Elf,
                Architecture::Aarch64,
                "aarch64-unknown-linux-musl",
            ),
            (
                BinaryFormat::MachO,
                Architecture::X86_64,
                "x86_64-apple-darwin",
            ),
            (
                BinaryFormat::MachO,
                Architecture::Aarch64,
                "aarch64-apple-darwin",
            ),
        ] {
            let data = fixture(format, architecture, target, 1);
            assert_eq!(inspect(&data).unwrap()["manifest"]["target"], target);
            assert!(inspect(&fixture(format, architecture, target, 2)).is_err());
        }
    }

    #[test]
    fn rejects_wrong_architecture_format_and_missing_metadata() {
        for (format, architecture, target) in [
            (
                BinaryFormat::Elf,
                Architecture::X86_64,
                "aarch64-unknown-linux-gnu",
            ),
            (
                BinaryFormat::MachO,
                Architecture::X86_64,
                "x86_64-unknown-linux-gnu",
            ),
        ] {
            assert!(inspect(&fixture(format, architecture, target, 1)).is_err());
        }
        assert!(inspect(b"malformed").is_err());
        let binary = Object::new(
            BinaryFormat::MachO,
            Architecture::Aarch64,
            Endianness::Little,
        );
        assert!(inspect(&binary.write().unwrap()).is_err());
    }
}
