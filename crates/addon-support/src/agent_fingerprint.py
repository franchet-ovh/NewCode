"""Hash the container worktree with the same format as worktree_fingerprint."""
import hashlib
import os
import stat
import struct
import subprocess
import sys

os.chdir(sys.argv[1])
names = subprocess.check_output(
    ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"]
)
digest = hashlib.sha256()
for name in sorted(set(names.split(b"\0")) - {b""}):
    digest.update(struct.pack("<Q", len(name)))
    digest.update(name)
    try:
        info = os.lstat(name)
    except FileNotFoundError:
        digest.update(b"deleted")
        continue
    digest.update(struct.pack("<I", info.st_mode))
    if stat.S_ISLNK(info.st_mode):
        digest.update(b"link")
        digest.update(os.readlink(name))
    elif stat.S_ISREG(info.st_mode):
        digest.update(b"file")
        digest.update(struct.pack("<Q", info.st_size))
        with open(name, "rb") as source:
            for chunk in iter(lambda: source.read(65536), b""):
                digest.update(chunk)
    else:
        sys.exit("Agent worktree contains an unsupported directory/submodule entry")
print(digest.hexdigest())
