"""Extract build archives containing only regular files and directories.

Bookworm's Python lacks tarfile's extraction filters. These build payloads do
not need links or special files, so reject them instead of using extractall.
"""
from pathlib import Path, PurePosixPath
import shutil
import tarfile


def extract(archive, destination):
    destination = Path(destination).resolve()
    destination.mkdir(parents=True, exist_ok=True)
    seen = set()
    for member in archive:
        relative = PurePosixPath(member.name)
        if relative.is_absolute() or '..' in relative.parts or not relative.parts or relative in seen:
            raise tarfile.ExtractError(f'Invalid or duplicate archive path: {member.name}')
        seen.add(relative)
        path = destination / str(relative)
        if not path.resolve().is_relative_to(destination) or path.is_symlink():
            raise tarfile.ExtractError(f'Archive path escapes destination: {member.name}')
        if member.isdir():
            path.mkdir(parents=True, exist_ok=True)
        elif member.isfile():
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(member) as source, path.open('xb') as output:
                shutil.copyfileobj(source, output)
            # Never restore ownership, setuid/setgid, or world-writable modes.
            path.chmod(0o755 if member.mode & 0o111 else 0o644)
        else:
            raise tarfile.ExtractError(f'Archive links and special files are unsupported: {member.name}')
