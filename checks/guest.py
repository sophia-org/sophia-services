"""Drive Sophia's full development guest with two separately built binaries."""
from contextlib import chdir
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from full_guest import FullGuest
import puredarwin


class Provider:
    def __init__(self, folder):
        self.folder = folder

    def files(self):
        Path("unused").touch()
        return [(self.folder / "session", "rust-launch"),
                (self.folder / "system", "channel-probe"), ("unused", "probe.sb")]

    def check(self, log):
        lines = [line for line in log.splitlines() if line.startswith(b"cycle ")]
        for line in lines:
            print(line.decode())
        if (b"SYSTEM verified" not in log or len(lines) != 4
                or b"cs_invalid_page" in log or b"count is larger than expected" in log):
            raise ValueError(f"system provider failed {log[-1600:]!r}")


if __name__ == "__main__":
    folder, kernel, bundle = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    guest = FullGuest(bundle, kernel, puredarwin.verify, development_control=True)
    with TemporaryDirectory() as tmp, chdir(tmp):
        puredarwin.boot(None, None, Provider(folder), guest)
    print("PASS  PureDarwin system provider")
