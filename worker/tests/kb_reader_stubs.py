"""Misbehaving readers for the tests of the reading sandbox."""

import os
import sys
import time

from bbb_worker.kb import sandbox
from bbb_worker.kb.chunk import Block


def read(root, path):
    if path.name.startswith("modules"):
        missing = [name for name in sandbox._LIBRARIES if name not in sys.modules]
        return [Block(" ".join(missing) or "all loaded")]
    if path.name.startswith("hang"):
        time.sleep(600)
    if path.name.startswith("hog"):
        hoard = []
        while True:
            hoard.append(bytearray(32 * 1024 * 1024))
    if path.name.startswith("crash"):
        os._exit(3)
    if path.name.startswith("noisy"):
        print("library output")
        os.write(1, b"native output\n")
    if path.name.startswith("broken"):
        import a_library_that_is_not_installed  # noqa: F401
    return sandbox.read_file(root, path)
