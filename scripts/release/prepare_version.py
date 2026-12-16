"""Validate release versions and prepare immutable version-bump PR contents."""
from pathlib import Path
import re
import tomllib


def release_version(tag):
    version = tag.removeprefix("v")
    number = r"(?:0|[1-9][0-9]*)"
    identifier = r"[0-9A-Za-z-]+"
    if not re.fullmatch(rf"{number}\.{number}\.{number}(?:-{identifier}(?:\.{identifier})*)?(?:\+{identifier}(?:\.{identifier})*)?", version):
        raise ValueError(f"Release tag must be a semantic version with optional v prefix: {tag!r}")
    prerelease = version.split("+", 1)[0].partition("-")[2]
    if any(part.isdigit() and len(part) > 1 and part.startswith("0") for part in prerelease.split(".")):
        raise ValueError("Numeric prerelease identifiers must not have leading zeros")
    if any(int(part) > 2**64 - 1 for part in version.split("-", 1)[0].split("+", 1)[0].split(".")):
        raise ValueError("Release version components exceed Cargo's supported range")
    return version


def replace_version(text, version):
    text, count = re.subn(r'(?m)^version\s*=\s*["\'][^"\']*["\']', f'version = "{version}"', text)
    if count != 1:
        raise ValueError("Expected exactly one version in TOML section")
    return text


def validate_versions(tag, root=Path(".")):
    version = release_version(tag)
    path = root / "Cargo.toml"
    if tomllib.loads(path.read_text())["package"]["version"] != version:
        raise ValueError(f"Cargo version does not match release: {path}")
    return version


def editor_version_files(project_text, lock_text, tag):
    """Prepare PR contents without writing or stamping the build checkout."""
    return cargo_version_files(project_text, lock_text, release_version(tag))


def cargo_version_files(project_text, lock_text, version):
    """Update only the Cargo package and its local lockfile entry."""
    name = tomllib.loads(project_text)['package']['name']
    sections = re.split(r'(?m)(?=^\[)', project_text)
    matches = 0
    for index, section in enumerate(sections):
        if section.startswith('[package]\n'):
            sections[index] = replace_version(section, version)
            matches += 1
    if matches != 1:
        raise ValueError('Expected one Cargo package section')
    blocks = lock_text.split('[[package]]')
    matches = 0
    for index in range(1, len(blocks)):
        package = tomllib.loads(blocks[index])
        if package['name'] == name and 'source' not in package:
            blocks[index] = replace_version(blocks[index], version)
            matches += 1
    if matches != 1:
        raise ValueError('Expected one local package in Cargo.lock')
    result = {'Cargo.toml': ''.join(sections), 'Cargo.lock': '[[package]]'.join(blocks)}
    for value in result.values():
        tomllib.loads(value)
    return result
