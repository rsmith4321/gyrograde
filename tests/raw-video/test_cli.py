"""Run against a newly built app: GYROGRADE_BIN=/path/to/gyroflow python3 -m unittest discover -s tests/raw-video -v."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest

BINARY = os.environ.get("GYROGRADE_BIN")
FFMPEG = shutil.which("ffmpeg")
WIDTH, HEIGHT = 256, 144
FPS = "60000/1001"
FORMAT = "yuv444p10le"
SPEC = f"{WIDTH}x{HEIGHT},{FPS},{FORMAT}"
FRAME_BYTES = WIDTH * HEIGHT * 6
FRAMES = 12
OUTPUT = ["-p", '{"interpolation":"bilinear","audio":false}']
SYNC = ["-s", '{"do_autosync":false}']


@unittest.skipUnless(BINARY and FFMPEG, "requires GYROGRADE_BIN and ffmpeg")
class RawVideoCli(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="gyrograde-raw-cli-")
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name)
        self.env = dict(os.environ, GYROGRADE_DATA_DIR=str(self.path / "profile"))
        self.source = self.path / "source.mov"
        subprocess.run(
            [FFMPEG, "-v", "error", "-f", "lavfi", "-i", f"testsrc2=size={WIDTH}x{HEIGHT}:rate={FPS}",
             "-frames:v", str(FRAMES), "-c:v", "ffv1", "-pix_fmt", FORMAT, "-color_range", "tv", str(self.source)],
            check=True, capture_output=True, timeout=30,
        )
        self.samples = subprocess.check_output(
            [FFMPEG, "-v", "error", "-i", str(self.source), "-an",
             "-c:v", "rawvideo", "-pix_fmt", FORMAT, "-f", "rawvideo", "pipe:1"],
            timeout=30,
        )
        self.gyro = self.path / "motion.gcsv"
        self.gyro.write_text(
            "GYROFLOW IMU LOG\nversion,1.3\nid,synthetic\norientation,XYZ\ntscale,0.001\n"
            "gscale,1\nascale,1\nt,gx,gy,gz,ax,ay,az\n"
            + "".join(f"{t},0,0,0,0,0,1\n" for t in range(0, 210)),
            encoding="utf-8",
        )
        self.lens = self.path / "lens.json"
        self.lens.write_text(json.dumps({
            "name": "Synthetic lens",
            "calibrator_version": "1.6.3",
            "calib_dimension": {"w": WIDTH, "h": HEIGHT},
            "orig_dimension": {"w": WIDTH, "h": HEIGHT},
            "input_horizontal_stretch": 1.0,
            "input_vertical_stretch": 1.0,
            "fps": 60000 / 1001,
            "distortion_model": "opencv_standard",
            "fisheye_params": {
                "camera_matrix": [[180, 0, WIDTH / 2], [0, 180, HEIGHT / 2], [0, 0, 1]],
                "distortion_coeffs": [0, 0, 0, 0],
            },
        }), encoding="utf-8")

    def invoke(self, *args, samples=None):
        return subprocess.run([BINARY, *map(str, args)], input=samples, capture_output=True,
                              cwd=self.path, env=self.env, timeout=60)

    def test_streams_only_complete_video_frames_to_stdout(self):
        result = self.invoke(self.source, "--raw-stdout", SPEC, "--stdout-progress", *OUTPUT, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertEqual(len(result.stdout), FRAMES * FRAME_BYTES)
        self.assertIn(b"Rendering completed", result.stderr)
        self.assertNotEqual(result.stdout[:FRAME_BYTES], result.stdout[-FRAME_BYTES:])

    def test_saved_project_can_stream_raw_video(self):
        project = self.path / "source.gyroflow"
        result = self.invoke(self.source, "--export-project", "2", *OUTPUT, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertTrue(project.is_file())
        result = self.invoke(project, "--raw-stdout", SPEC, *OUTPUT, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertEqual(len(result.stdout), FRAMES * FRAME_BYTES)

    def test_raw_stdin_and_stdout_agree_with_container_input(self):
        motion = (self.lens, "--gyro-file", self.gyro)
        expected = self.invoke(self.source, *motion, "--raw-stdout", SPEC, *OUTPUT, *SYNC)
        actual = self.invoke(*motion, "--raw-stdin", SPEC, "--raw-stdout", SPEC, *OUTPUT, *SYNC,
                             samples=self.samples)
        self.assertEqual(expected.returncode, 0, expected.stderr.decode(errors="replace"))
        self.assertEqual(actual.returncode, 0, actual.stderr.decode(errors="replace"))
        self.assertEqual(actual.stdout, expected.stdout)

    def test_threaded_raw_encoder_keeps_each_rendered_frame(self):
        # Uniform moving test colors expose stale rows even if just one plane from
        # the next frame is written while the encoder still reads the previous one.
        colors = [(256, 384, 640), (768, 640, 384)] * (FRAMES // 2)
        pixels = WIDTH * HEIGHT
        samples = b"".join(value.to_bytes(2, "little") * pixels for color in colors for value in color)
        result = self.invoke(self.lens, "--gyro-file", self.gyro, "--raw-stdin", SPEC,
                             "--raw-stdout", SPEC, *OUTPUT, *SYNC, samples=samples)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertEqual(len(result.stdout), len(samples))
        for frame, color in enumerate(colors):
            for plane, expected in enumerate(color):
                start = frame * FRAME_BYTES + plane * pixels * 2
                for row in range(HEIGHT // 4, 3 * HEIGHT // 4, 4):
                    for column in range(WIDTH // 4, 3 * WIDTH // 4, 8):
                        offset = start + 2 * (row * WIDTH + column)
                        sample = int.from_bytes(result.stdout[offset:offset + 2], "little")
                        self.assertLessEqual(abs(sample - expected), 2, (frame, plane, row, column, sample))

    def test_raw_stdin_can_render_to_a_normal_file_in_the_working_directory(self):
        output = self.path / "from-stdin.mp4"
        options = json.dumps({
            "output_filename": output.name,
            "codec": "H.264/AVC",
            "use_gpu": False,
            "audio": False,
            "interpolation": "bilinear",
            "encoder_options": "-pix_fmt yuv420p",
        })
        result = self.invoke(self.lens, "--gyro-file", self.gyro, "--raw-stdin", SPEC,
                             "-p", options, *SYNC, samples=self.samples)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertTrue(output.is_file())
        encoded = subprocess.check_output(
            [FFMPEG, "-v", "error", "-i", str(output), "-an",
             "-c:v", "rawvideo", "-pix_fmt", "yuv420p", "-f", "rawvideo", "pipe:1"],
            timeout=30,
        )
        self.assertEqual(len(encoded), FRAMES * WIDTH * HEIGHT * 3 // 2)

    def test_rejected_attached_raw_stdout_option_keeps_stdout_empty(self):
        result = self.invoke(self.source, f"--raw-stdout={SPEC}")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"--raw-stdout=", result.stderr)

    def test_partial_raw_input_and_bad_frame_rate_fail_cleanly(self):
        result = self.invoke(self.lens, "--gyro-file", self.gyro, "--raw-stdin", SPEC,
                             "--raw-stdout", SPEC, samples=self.samples[:-1])
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"Incomplete raw frame", result.stderr)

        result = self.invoke(self.source, "--raw-stdout", f"{WIDTH}x{HEIGHT},30,{FORMAT}")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"requires the video frame rate", result.stderr)

    def test_variable_cadence_is_rejected_instead_of_compressing_timeline(self):
        source = self.path / "variable.mp4"
        subprocess.run(
            [FFMPEG, "-v", "error", "-f", "lavfi", "-i", f"testsrc2=size={WIDTH}x{HEIGHT}:rate=25",
             "-frames:v", "12", "-vf", "settb=1/1000,setpts=if(lt(N\\,5)\\,N*40\\,200+(N-5)*80)",
             "-enc_time_base", "1:1000", "-fps_mode", "vfr", "-c:v", "libx264", str(source)],
            check=True, capture_output=True, timeout=30,
        )
        result = self.invoke(source, "--raw-stdout", f"{WIDTH}x{HEIGHT},25,{FORMAT}", *OUTPUT, *SYNC)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"Variable frame rate is not supported for raw stdout", result.stderr)

    def test_quantized_fractional_matroska_and_separated_trim_ranges_stream(self):
        source = self.path / "fractional.mkv"
        subprocess.run([FFMPEG, "-v", "error", "-i", str(self.source), "-map", "0:v:0",
                        "-c", "copy", str(source)], check=True, capture_output=True, timeout=30)
        result = self.invoke(source, "--raw-stdout", SPEC, "--preset", '{"trim_ranges_ms":[[0,35],[100,165]]}',
                             *OUTPUT, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        rendered, remainder = divmod(len(result.stdout), FRAME_BYTES)
        self.assertEqual(remainder, 0)
        self.assertGreater(rendered, 1)
        self.assertLess(rendered, FRAMES)

    def test_closed_consumer_fails_without_retrying_the_stream(self):
        diagnostics = self.path / "diagnostics"
        with diagnostics.open("wb") as log:
            process = subprocess.Popen([BINARY, str(self.source), "--raw-stdout", SPEC, *OUTPUT, *SYNC],
                                       cwd=self.path, env=self.env, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.PIPE, stderr=log)
            # read() itself can block before wait() gets a chance to enforce its timeout.
            deadline = threading.Timer(60, process.kill)
            deadline.start()
            try:
                first_frame = process.stdout.read(FRAME_BYTES)
                process.stdout.close()
                status = process.wait(timeout=60)
            finally:
                deadline.cancel()
                deadline.join()
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
        self.assertEqual(len(first_frame), FRAME_BYTES)
        self.assertNotEqual(status, 0)
        self.assertIn(b"Raw stdout failed", diagnostics.read_bytes())

    def test_cpu_encoder_fallback_exits_successfully(self):
        output = self.path / "cpu-fallback.mp4"
        settings = json.dumps({
            "audio": False, "codec": "H.264/AVC", "use_gpu": True, "interpolation": "bilinear",
            "encoder_options": "-hwaccel_device gyrograde-missing-device -pix_fmt yuv420p",
            "output_filename": output.name,
        })
        result = self.invoke(self.source, "--rendering-device", "apple", "--stdout-progress", "-p", settings)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertIn(b"Rendering completed", result.stdout)
        self.assertTrue(output.is_file())

    def test_matroska_without_stream_duration_renders(self):
        source = self.path / "duration-export.mkv"
        subprocess.run(
            [FFMPEG, "-v", "error", "-i", str(self.source), "-c", "copy", str(source)],
            check=True, capture_output=True, timeout=30,
        )
        options = json.dumps({
            "codec": "H.264/AVC", "use_gpu": False, "audio": False,
            "interpolation": "bilinear", "encoder_options": "-pix_fmt yuv420p",
            "output_filename": "from-matroska.mp4",
        })
        result = self.invoke(source, "-p", options, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        encoded = subprocess.check_output(
            [FFMPEG, "-v", "error", "-i", str(self.path / "from-matroska.mp4"), "-an",
             "-c:v", "rawvideo", "-pix_fmt", "yuv420p", "-f", "rawvideo", "pipe:1"],
            timeout=30,
        )
        self.assertEqual(len(encoded), FRAMES * WIDTH * HEIGHT * 3 // 2)

    def test_regular_audio_and_video_streams_drain_successfully(self):
        source = self.path / "with-audio.mov"
        subprocess.run(
            [FFMPEG, "-v", "error", "-i", str(self.source), "-f", "lavfi",
             "-i", "sine=frequency=1000:sample_rate=48000:duration=0.2", "-map", "0:v", "-map", "1:a",
             "-c:v", "copy", "-c:a", "pcm_s16le", str(source)],
            check=True, capture_output=True, timeout=30,
        )
        options = json.dumps({
            "codec": "H.264/AVC", "use_gpu": False, "audio": True, "audio_codec": "AAC",
            "interpolation": "bilinear", "encoder_options": "-pix_fmt yuv420p",
            "output_filename": "encoded-with-audio.mp4",
        })
        result = self.invoke(source, "-p", options, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        samples = subprocess.check_output(
            [FFMPEG, "-v", "error", "-i", str(self.path / "encoded-with-audio.mp4"), "-map", "0:a:0",
             "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"],
            timeout=30,
        )
        self.assertGreater(len(samples), 0)

    def test_outputs_use_exact_printf_names_in_an_explicit_folder(self):
        folder = self.path / "deliverables 100%"
        folder.mkdir()
        for pattern, expected in [
            ("plain%d.png", {f"plain{i}.png" for i in range(1, FRAMES + 1)}),
            ("view_100%%_%03d.png", {f"view_100%_{i:03}.png" for i in range(1, FRAMES + 1)}),
        ]:
            with self.subTest(pattern=pattern):
                options = json.dumps({
                    "codec": "PNG Sequence", "audio": False, "interpolation": "bilinear",
                    "output_folder": str(folder), "output_filename": pattern,
                })
                previous = {p.name for p in folder.iterdir()}
                result = self.invoke(self.source, "-p", options, *SYNC)
                self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
                self.assertEqual({p.name for p in folder.iterdir()} - previous, expected)

    def test_preflight_refuses_later_frames_of_printf_sequences(self):
        for pattern, existing in [
            ("plain%d.png", "plain4.png"),
            ("padded%03d.png", "padded004.png"),
            ("percent_100%%_%03d.png", "percent_100%_004.png"),
        ]:
            with self.subTest(pattern=pattern):
                path = self.path / existing
                path.write_bytes(b"previous export")
                options = json.dumps({
                    "codec": "PNG Sequence", "audio": False, "interpolation": "bilinear",
                    "output_filename": pattern,
                })
                result = self.invoke(self.source, "-p", options, *SYNC)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"file_exists:", result.stderr)
                self.assertEqual(path.read_bytes(), b"previous export")

    def test_preflight_protects_a_later_frame_of_a_separate_trim(self):
        project = self.path / "source.gyroflow"
        result = self.invoke(self.source, "--export-project", "2", *OUTPUT, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        data = json.loads(project.read_text(encoding="utf-8"))
        folder = self.path / "deliverables" / "client"
        folder.mkdir(parents=True)
        data["output"].update({
            "codec": "PNG Sequence", "audio": False, "interpolation": "bilinear",
            "output_folder": str(folder), "output_filename": "clip_100%%_%03d.png",
            "export_trims_separately": True,
        })
        data["trim_ranges_ms"] = [[0, 75], [100, 190]]
        project.write_text(json.dumps(data), encoding="utf-8")
        existing = folder / "clip_100%_003-002.png"
        existing.write_bytes(b"previous output from trim two")
        result = self.invoke(project)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"file_exists:", result.stderr)
        self.assertEqual(existing.read_bytes(), b"previous output from trim two")
        self.assertEqual(list(folder.iterdir()), [existing])

    def test_normal_video_filename_with_printf_text_is_retained(self):
        name = "literal_%05d.mp4"
        options = json.dumps({
            "codec": "H.264/AVC", "use_gpu": False, "audio": False, "interpolation": "bilinear",
            "encoder_options": "-pix_fmt yuv420p", "output_filename": name,
        })
        result = self.invoke(self.source, "-p", options, *SYNC)
        self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertTrue((self.path / name).is_file())

    def test_frame_write_failure_after_first_frame_fails_render(self):
        blocked = self.path / "sequence_00002.png"
        blocked.mkdir()
        options = json.dumps({
            "codec": "PNG Sequence", "codec_options": "8-bit", "audio": False,
            "interpolation": "bilinear", "output_filename": "sequence_%05d.png",
        })
        result = self.invoke(self.source, "--overwrite", "-p", options, *SYNC)
        self.assertNotEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
        self.assertTrue((self.path / "sequence_00001.png").is_file(), result.stderr.decode(errors="replace"))
        self.assertTrue(blocked.is_dir())
        self.assertFalse((self.path / "sequence_00003.png").exists())

    def test_invalid_regular_input_exits_unsuccessfully(self):
        invalid = self.path / "broken.mp4"
        invalid.write_bytes(b"This is not a video")
        result = self.invoke(invalid)
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
