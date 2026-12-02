#!/usr/bin/env python3
"""Compare a GyroGrade export using -vf with an independent FFmpeg decode."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def run(command, directory, *, expected_success=True):
    env = {**os.environ, 'GYROGRADE_DATA_DIR': str(directory / 'profile')}
    result = subprocess.run(command, cwd=directory, env=env, capture_output=True, text=True)
    if (result.returncode == 0) != expected_success:
        raise RuntimeError(f'{command[0]} exited {result.returncode}:\n{result.stderr[-3000:]}\n{result.stdout[-3000:]}')
    return result.stdout, result.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('gyrograde', type=Path)
    parser.add_argument('--ffmpeg', default='ffmpeg')
    args = parser.parse_args()
    gyrograde = str(args.gyrograde.resolve(strict=True))
    ffmpeg = [args.ffmpeg, '-v', 'error', '-xerror']
    with tempfile.TemporaryDirectory(prefix='gyrograde-filter-check-') as temporary:
        folder = Path(temporary).resolve()
        lut = folder / 'Example LUT, Rec.709.cube'
        lut.write_text('LUT_3D_SIZE 2\n' + ''.join(f'{1-r} {g} {b}\n'
                       for b in (0, 1) for g in (0, 1) for r in (0, 1)), encoding='utf-8')
        graph = f"eq=gamma=1.5,lut3d=file='{lut.name}':interp=tetrahedral"
        run(ffmpeg + ['-f', 'lavfi', '-i', 'testsrc2=size=160x96:rate=24',
                      '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000', '-t', '1',
                      '-c:v', 'libx264', '-qp', '0', '-pix_fmt', 'yuv420p', '-c:a', 'aac', 'source.mp4'], folder)

        def export(filename, options, *, success=True):
            params = {'output_folder': folder.as_uri(), 'output_filename': filename,
                      'use_gpu': False, 'audio': True, 'encoder_options': options}
            return run([gyrograde, '--no-gpu-decoding', '-p', json.dumps(params),
                        str(folder / 'source.mp4')], folder, expected_success=success)

        export('neutral.mp4', '-qp 0')
        export('filtered.mp4', f'-qp 0 -vf "{graph}"')

        def hashes(media, track, *extra):
            output, _ = run(ffmpeg + ['-i', media, '-map', track, *extra,
                                      '-f', 'framehash', '-hash', 'sha256', '-'], folder)
            return [line for line in output.splitlines() if line.startswith('#tb') or not line.startswith('#')]

        reference = hashes('neutral.mp4', '0:v:0', '-vf', graph, '-pix_fmt', 'yuv420p')
        actual = hashes('filtered.mp4', '0:v:0', '-pix_fmt', 'yuv420p')
        if len(reference) != 25 or reference != actual:
            differences = sum(a != b for a, b in zip(reference, actual))
            raise RuntimeError(f'Decoded output does not match FFmpeg ({differences} frame hashes or timestamps differ)')
        if actual == hashes('neutral.mp4', '0:v:0', '-pix_fmt', 'yuv420p'):
            raise RuntimeError('The filter chain did not change the video')
        if hashes('neutral.mp4', '0:a:0') != hashes('filtered.mp4', '0:a:0'):
            raise RuntimeError('The video filter chain changed the decoded audio or audio timestamps')

        stdout, stderr = export('unsupported.mp4', '-vf fps=10', success=False)
        # A slim FFmpeg without fps rejects its positional argument while parsing.
        diagnostics = stdout + stderr
        expected_errors = ('Unsupported export video filter', 'Could not parse the video filter chain')
        if not any(message in diagnostics for message in expected_errors) or (folder / 'unsupported.mp4').exists():
            raise RuntimeError('An unsupported filter did not fail before publishing the export')
        print('24 decoded video frames and timestamps matched FFmpeg. Audio was unchanged, and an unsupported filter failed.')


if __name__ == '__main__':
    main()
