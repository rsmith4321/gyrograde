# Raw YUV command-line I/O

GyroGrade can stream stabilized frames to another process with `--raw-stdout`. You can also provide raw video on `--raw-stdin` and render to a regular video file, or use both options together. Each option takes `WIDTHxHEIGHT,FPS,PIX_FMT` with an integer frame rate or a rational such as `60000/1001`.

## Stream to FFmpeg

Use the same dimensions, frame rate, and pixel format on both sides of the pipe. Replace `gyroflow` with the path to the GyroGrade executable in your installation. On macOS it is inside `GyroGrade.app/Contents/MacOS/`. On Windows it is `Gyroflow.exe`. Use a shell that preserves binary pipes and waits for the pipeline to complete, such as Bash or PowerShell 7.4 or later.

```sh
set -o pipefail
gyroflow flight.gyroflow --raw-stdout 1920x1080,60000/1001,yuv444p10le |
  ffmpeg -f rawvideo -video_size 1920x1080 -framerate 60000/1001 \
    -pixel_format yuv444p10le -i pipe:0 -c:v libx265 finished.mp4
```

The input can be a video file or a saved Gyroflow project. GyroGrade uses the normal stabilization, trim, and color pipeline, then writes video frames to stdout without an intermediate video file. Output contains only tightly packed Y, U and V planes, with no audio, headers, timestamps, color tags, or motion data. Set any needed output color tags in the receiving tool. Logs and progress go to stderr. The source must be constant frame rate, and the requested rate must match the project's effective rate. GyroGrade checks the source's frame timing and fails on variable cadence. If the mismatch is detected during rendering or the pipe closes early, the receiver may already have some frames. Use the pipeline exit status to tell a complete stream from a partial one. Raw stdout does not accept variable speed or separate output files for individual trims.

## Read from stdin

Raw frames carry no motion data or lens information. Supply a lens profile and a readable external gyro log. The external log must correspond to the frames and timeline you're providing. An optional stabilization preset can carry sync offsets and other adjustments.

```sh
set -o pipefail
ffmpeg -i flight.mp4 -f rawvideo -pix_fmt yuv420p10le pipe:1 |
  gyroflow lens-profile.json --gyro-file flight.gcsv \
    --raw-stdin 1920x1080,60000/1001,yuv420p10le \
    -p '{"output_filename":"stabilized.mp4","codec":"H.265/HEVC","audio":false}'
```

GyroGrade expects progressive, square-pixel, limited-range YUV input. It adds seekable YUV4MPEG2 headers in a temporary file without re-encoding the frame samples. The input spool must finish before synchronization and rendering can seek through the clip. Allow temporary disk space roughly equal to the size of the raw input. An empty stream or an incomplete frame fails the command. For stdin-only processing the default output folder is the working directory.

Both flags support `yuv420p`, `yuv422p`, `yuv444p`, `yuv420p10le`, `yuv422p10le`, and `yuv444p10le`. Use even dimensions on subsampled axes. For 10-bit input, each sample occupies one little-endian 16-bit word.
