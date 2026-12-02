"""Desktop export protection. Set GYROGRADE_BIN to a built application executable."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest


BINARY = os.environ.get("GYROGRADE_BIN")
FFMPEG = shutil.which("ffmpeg")


@unittest.skipUnless(BINARY and FFMPEG, "requires GYROGRADE_BIN and ffmpeg")
class ExportPublication(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="gyrograde-output-")
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name)
        self.env = dict(os.environ, GYROGRADE_DATA_DIR=str(self.folder / "profile"))
        self.clip = self.folder / "source.mp4"
        subprocess.run([
            FFMPEG, "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
            "-t", "2", "-c:v", "libx264", "-threads", "2", str(self.clip),
        ], check=True, capture_output=True, timeout=30)
        self.destination = self.folder / "finished.mp4"
        options = {"codec": "H.264/AVC", "audio": False, "use_gpu": False,
                   "output_folder": self.folder.as_uri(), "output_filename": self.destination.name}
        self.command = [BINARY, str(self.clip), "--stdout-progress", "-p", json.dumps(options)]

    def test_another_file_created_during_export_survives(self):
        sentinel = b"written by another application while the export was running"
        with subprocess.Popen(self.command, cwd=self.folder, env=self.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
            try:
                deadline = time.monotonic() + 30
                while not any(self.folder.glob(".gyrograde-*.tmp")):
                    self.assertIsNone(process.poll(), "Export ended before the publication test")
                    self.assertLess(time.monotonic(), deadline, "Render did not create a temporary output")
                    time.sleep(0.002)
                with self.destination.open("xb") as file:
                    file.write(sentinel)
                stdout, stderr = process.communicate(timeout=90)
            finally:
                if process.poll() is None:
                    process.kill()
            self.assertNotEqual(process.returncode, 0, stderr[-1200:])
            self.assertNotIn(b"Rendering completed", stdout)
        self.assertEqual(self.destination.read_bytes(), sentinel)
        self.assertFalse(list(self.folder.glob(".gyrograde-*.tmp")))

    def test_overwrite_cannot_replace_source_footage(self):
        before = self.clip.read_bytes()
        options = {"output_folder": self.folder.as_uri(), "output_filename": self.clip.name,
                   "codec": "H.264/AVC", "audio": False, "use_gpu": False}
        result = subprocess.run([BINARY, str(self.clip), "--overwrite", "-p", json.dumps(options)],
                                cwd=self.folder, env=self.env, capture_output=True, timeout=90)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.clip.read_bytes(), before)
        self.assertFalse(list(self.folder.glob(".gyrograde-*.tmp")))

    def test_directory_as_destination_is_an_error_and_temp_file_is_removed(self):
        self.destination.mkdir()
        result = subprocess.run([*self.command, "--overwrite"], cwd=self.folder, env=self.env,
                                capture_output=True, timeout=90)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn(b"Rendering completed", result.stdout)
        self.assertTrue(self.destination.is_dir())
        self.assertFalse(list(self.folder.glob(".gyrograde-*.tmp")))


if __name__ == "__main__":
    unittest.main()
