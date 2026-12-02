// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

#[derive(Clone, Debug)]
pub(crate) struct RawVideoSpec {
    pub width: usize,
    pub height: usize,
    fps: (u32, u32),
    pub pixel_format: &'static str,
    chroma: &'static str,
    frame_bytes: usize,
}

impl RawVideoSpec {
    pub fn fps(&self) -> f64 {
        self.fps.0 as f64 / self.fps.1 as f64
    }
}

impl std::str::FromStr for RawVideoSpec {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let [size, fps, format] = value.split(',').collect::<Vec<_>>().as_slice()
            .try_into().map_err(|_| "Expected WIDTHxHEIGHT,FPS,PIX_FMT".to_owned())?;
        let (width, height) = size.split_once('x').ok_or("Expected WIDTHxHEIGHT")?;
        let dimension = |part: &str| {
            part.parse::<usize>().ok().filter(|n| (16..=16384).contains(n))
                .ok_or_else(|| format!("Invalid dimension {part}; expected 16 to 16384 pixels"))
        };
        let (width, height) = (dimension(width)?, dimension(height)?);
        let (num, den) = fps.split_once('/').unwrap_or((fps, "1"));
        let fps_part = |part: &str| {
            part.parse::<u32>().ok().filter(|n| (1..=i32::MAX as u32).contains(n))
                .ok_or_else(|| format!("Invalid frame-rate component {part}"))
        };
        let fps = (fps_part(num)?, fps_part(den)?);
        if fps.0 as f64 / fps.1 as f64 > 1000.0 || fps.0 as f64 / (fps.1 as f64) < 0.001 {
            return Err("Expected a frame rate between 0.001 and 1000 fps".into());
        }
        let (pixel_format, chroma, sub_x, sub_y, sample_bytes) = match format {
            "yuv420p"     => ("yuv420p",     "420mpeg2", 2, 2, 1),
            "yuv422p"     => ("yuv422p",     "422",      2, 1, 1),
            "yuv444p"     => ("yuv444p",     "444",      1, 1, 1),
            "yuv420p10le" => ("yuv420p10le", "420p10",   2, 2, 2),
            "yuv422p10le" => ("yuv422p10le", "422p10",   2, 1, 2),
            "yuv444p10le" => ("yuv444p10le", "444p10",   1, 1, 2),
            _ => return Err(format!("Unsupported raw pixel format {format}")),
        };
        if width % sub_x != 0 || height % sub_y != 0 {
            return Err("Dimensions must be even on the subsampled axes".into());
        }
        let frame_bytes = (width * height + 2 * (width / sub_x) * (height / sub_y)) * sample_bytes;
        Ok(Self { width, height, fps, pixel_format, chroma, frame_bytes })
    }
}

pub(crate) fn stage_stdin(spec: &RawVideoSpec, path: &Path) -> io::Result<()> {
    let mut input = BufReader::new(io::stdin().lock());
    let mut file = BufWriter::new(std::fs::File::create(path)?);
    wrap_y4m(spec, &mut input, &mut file)
}

pub(crate) struct RawFrameCadence {
    interval_us: f64,
    tolerance_us: f64,
    first: Option<i64>,
    previous: Option<i64>,
    frame_index: u64,
}

impl RawFrameCadence {
    pub fn new(nominal_fps: f64, average_fps: f64, frames: i64, source_time_base: f64) -> Result<Self, String> {
        let known_rate = |rate: f64| rate.is_finite() && rate > 0.0;
        // An average from a short file or edit list can differ by an edge frame.
        // Treat only a material disagreement between known rates as a preflight failure.
        if known_rate(nominal_fps) && known_rate(average_fps) && frames > 0 {
            let relative_difference = (nominal_fps / average_fps - 1.0).abs();
            if relative_difference > 0.01 && relative_difference * frames as f64 > 2.0 {
                return Err(format!("Variable frame rate is not supported for raw stdout (nominal {nominal_fps:.6} fps, average {average_fps:.6} fps)"));
            }
        }
        let rate = if known_rate(nominal_fps) { nominal_fps } else { average_fps };
        if !known_rate(rate) {
            return Err("Raw stdout requires a known constant source frame rate".into());
        }
        Ok(Self {
            interval_us: 1_000_000.0 / rate,
            // Two endpoint timestamps can round in opposite directions within one
            // demuxer clock tick. Allow rescaling to FFmpeg's microsecond clock too.
            tolerance_us: (source_time_base.abs() * 1_000_000.0).ceil().max(1.0) + 2.0,
            first: None,
            previous: None,
            frame_index: 0,
        })
    }

    pub fn reset(&mut self) {
        self.first = None;
        self.previous = None;
        self.frame_index = 0;
    }

    pub fn observe(&mut self, timestamp_us: i64) -> Result<(), String> {
        let first = *self.first.get_or_insert(timestamp_us);
        let elapsed = timestamp_us as f64 - first as f64;
        let expected = self.frame_index as f64 * self.interval_us;
        if self.previous.is_some_and(|previous| timestamp_us <= previous)
            || (elapsed - expected).abs() > self.tolerance_us
        {
            return Err(format!("Variable frame rate is not supported for raw stdout (frame {} within the trim is at {elapsed:.0} µs, expected {expected:.0} µs)", self.frame_index + 1));
        }
        self.previous = Some(timestamp_us);
        self.frame_index += 1;
        Ok(())
    }
}

// FFmpeg expects to seek while synchronizing, analyzing and rendering trims.
// Use a seekable spool, adding only Y4M headers to the incoming frame bytes.
fn wrap_y4m(spec: &RawVideoSpec, input: &mut impl Read, file: &mut impl Write) -> io::Result<()> {
    let (num, den) = spec.fps;
    writeln!(file, "YUV4MPEG2 W{} H{} F{num}:{den} Ip A1:1 C{} XCOLORRANGE=LIMITED", spec.width, spec.height, spec.chroma)?;
    let mut frames = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = input.take(spec.frame_bytes as u64).read(&mut buffer)?;
        if count == 0 {
            break;
        }
        file.write_all(b"FRAME\n")?;
        file.write_all(&buffer[..count])?;
        let remaining = (spec.frame_bytes - count) as u64;
        if io::copy(&mut input.take(remaining), file)? != remaining {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("Incomplete raw frame {}", frames + 1)));
        }
        frames += 1;
    }
    if frames == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Raw input contained no frames"));
    }
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_two_10_bit_frames_without_changing_the_samples() {
        let spec: RawVideoSpec = "16x16,60000/1001,yuv422p10le".parse().unwrap();
        let pattern: Vec<u8> = (0..2 * 1024).map(|i| (i / 1024 + i % 127) as u8).collect();
        let mut output = Vec::new();
        wrap_y4m(&spec, &mut pattern.as_slice(), &mut output).unwrap();
        let header = b"YUV4MPEG2 W16 H16 F60000:1001 Ip A1:1 C422p10 XCOLORRANGE=LIMITED\n";
        assert!(output.starts_with(header));
        for (index, frame) in output[header.len()..].chunks_exact(1030).enumerate() {
            assert_eq!(&frame[..6], b"FRAME\n");
            assert_eq!(&frame[6..], &pattern[index * 1024..(index + 1) * 1024]);
        }
        assert_eq!(output.len(), header.len() + 2060);
    }

    #[test]
    fn rejects_empty_and_partial_input() {
        let spec: RawVideoSpec = "16x16,24,yuv420p".parse().unwrap();
        for bytes in [Vec::new(), vec![0; 391]] {
            assert_eq!(wrap_y4m(&spec, &mut bytes.as_slice(), &mut Vec::new()).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn checks_rate_format_and_chroma_alignment() {
        for invalid in ["16x17,30,yuv420p", "17x16,30,yuv422p", "16x16,0,yuv444p", "16x16,30/0,yuv444p", "16x16,30,rgb24"] {
            assert!(invalid.parse::<RawVideoSpec>().is_err(), "{invalid}");
        }
        let odd: RawVideoSpec = "17x17,24000/1001,yuv444p".parse().unwrap();
        assert_eq!(odd.frame_bytes, 3 * 17 * 17);
    }

    #[test]
    fn cadence_allows_fractional_matroska_clock_and_resets_at_trims() {
        let fps = 60_000.0 / 1_001.0;
        let mut cadence = RawFrameCadence::new(fps, fps, 0, 0.001).unwrap();
        for i in 0..150 {
            let quantized = (i as f64 * 1000.0 / fps).round() as i64 * 1000;
            cadence.observe(5_000_000 + quantized).unwrap();
        }
        cadence.reset();
        cadence.observe(10_000_000).unwrap();
        cadence.observe(10_016_000).unwrap();
        assert!(cadence.observe(10_049_000).is_err());
        assert!(RawFrameCadence::new(25.0, 18.75, 12, 0.001).is_err());
    }
}
