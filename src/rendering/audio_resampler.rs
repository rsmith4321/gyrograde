// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2022 Maik <myco at gmx>

use ffmpeg_next::{ format, software, frame, channel_layout::ChannelLayout, Error };


pub struct AudioResampler {
    resampler: software::resampling::Context,
    src_frame: frame::Audio,
    buffer_frame: frame::Audio,
    chunk_size: usize,
    src_frame_offset: usize,
    buffer_frame_offset: usize
}

impl AudioResampler {
    pub fn new(
        (in_format, in_layout, in_rate): (format::Sample, ChannelLayout, u32),
        (out_format, out_layout, out_rate): (format::Sample, ChannelLayout, u32),
        chunk_size: usize
    ) -> Result<Self, Error> {

        let resampler = software::resampler(
            (in_format, in_layout, in_rate),
            (out_format, out_layout, out_rate)
        )?;

        let src_frame = frame::Audio::empty();
        let buffer_frame = frame::Audio::new(out_format, chunk_size, out_layout);

        Ok(Self {
            resampler,
            src_frame,
            buffer_frame,
            chunk_size,
            src_frame_offset: 0,
            buffer_frame_offset: 0
        })
    }

    pub fn new_frame(&mut self, in_frame: &mut frame::Audio) -> Result<(), Error> {
        self.src_frame = frame::Audio::empty();
        self.src_frame.set_pts(in_frame.pts());

        unsafe {
            if self.src_frame.is_empty() {
                (*self.src_frame.as_mut_ptr()).sample_rate = self.resampler.output().rate as i32;
                self.src_frame.alloc(
                    self.resampler.output().format,
                    in_frame.samples(),
                    self.resampler.output().channel_layout,
                );
            }
            ffmpeg_next::ffi::swr_config_frame(self.resampler.as_mut_ptr(), self.src_frame.as_mut_ptr(), in_frame.as_ptr());
        }
        // in_frame.set_channel_layout(self.resampler.input().channel_layout);
        self.resampler.run(in_frame, &mut self.src_frame)?;

        self.src_frame_offset = 0;
        Ok(())
    }

    fn make_buffer_writable(&mut self) -> Result<(), Error> {
        // The encoder may retain a reference to the previous output's samples.
        let result = unsafe { ffmpeg_next::ffi::av_frame_make_writable(self.buffer_frame.as_mut_ptr()) };
        if result < 0 { return Err(Error::from(result)); }
        Ok(())
    }

    pub fn run(&mut self) -> Result<Option<&frame::Audio>, Error> {
        let in_frame_samples = self.src_frame.samples();
        if self.src_frame_offset < in_frame_samples {
            self.make_buffer_writable()?;
            let buf_space = self.chunk_size - self.buffer_frame_offset;
            let copy_samples = buf_space.min(in_frame_samples - self.src_frame_offset);

            let bytes_per_sample = self.resampler.output().format.bytes();
            let dest_byte_offset = self.buffer_frame_offset * bytes_per_sample;
            let src_byte_offset = self.src_frame_offset * bytes_per_sample;

            let channels = self.resampler.output().channel_layout.channels().max(1) as usize;
            if self.resampler.output().format.is_planar() {
                for c in 0..channels {
                    unsafe {
                        let dst_ptr = (*self.buffer_frame.as_mut_ptr()).data[c].add(dest_byte_offset);
                        let src_ptr = (*self.src_frame.as_ptr()).data[c].add(src_byte_offset);
                        std::ptr::copy_nonoverlapping::<u8>(src_ptr, dst_ptr, copy_samples * bytes_per_sample);
                    }
                }
            } else {
                unsafe {
                    let dst_ptr = (*self.buffer_frame.as_mut_ptr()).data[0].add(dest_byte_offset * channels);
                    let src_ptr = (*self.src_frame.as_ptr()).data[0].add(src_byte_offset * channels);
                    std::ptr::copy_nonoverlapping::<u8>(src_ptr, dst_ptr, copy_samples * bytes_per_sample * channels);
                }
            }

            if self.buffer_frame_offset == 0 {
                self.buffer_frame.set_pts(Some(self.src_frame.pts().unwrap() + (self.src_frame_offset as i64)));
            }

            self.src_frame_offset += copy_samples;
            self.buffer_frame_offset += copy_samples;

            if self.buffer_frame_offset >= self.chunk_size {
                self.buffer_frame.set_samples(self.chunk_size);
                self.buffer_frame_offset = 0;
                return Ok(Some(&self.buffer_frame));
            }
        }

        Ok(None)
    }

    pub fn flush(&mut self) -> Result<Option<&frame::Audio>, Error> {
        if self.buffer_frame_offset > 0 {
            let missing_samples = self.chunk_size - self.buffer_frame_offset;
            if missing_samples > 0 {
                self.make_buffer_writable()?;
                let bytes_per_sample = self.resampler.output().format.bytes();
                let dest_byte_offset = self.buffer_frame_offset * bytes_per_sample;

                let channels = self.resampler.output().channel_layout.channels().max(1) as usize;
                if self.resampler.output().format.is_planar() {
                    for c in 0..channels {
                        unsafe {
                            let dst_ptr = (*self.buffer_frame.as_mut_ptr()).data[c].add(dest_byte_offset);
                            std::ptr::write_bytes::<u8>(dst_ptr, 0,missing_samples * bytes_per_sample);
                        }
                    }
                } else {
                    unsafe {
                        let dst_ptr = (*self.buffer_frame.as_mut_ptr()).data[0].add(dest_byte_offset * channels);
                        std::ptr::write_bytes::<u8>(dst_ptr, 0, missing_samples * bytes_per_sample * channels);
                    }
                }
            }

            self.buffer_frame.set_samples(self.chunk_size);

            self.buffer_frame_offset = 0;
            Ok(Some(&self.buffer_frame))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_next::format::sample::Type;

    fn input(sample_format: format::Sample, count: usize, pts: i64, value: u8) -> frame::Audio {
        let mut audio = frame::Audio::new(sample_format, count, ChannelLayout::STEREO);
        audio.set_rate(48000);
        audio.set_pts(Some(pts));
        for plane in 0..audio.planes() {
            audio.data_mut(plane).fill(value);
        }
        audio
    }

    fn hold_samples(audio: &frame::Audio) -> frame::Audio {
        // Simulate FFmpeg's av_frame_ref instead of making a deep Rust clone.
        let reference = unsafe { ffmpeg_next::ffi::av_frame_clone(audio.as_ptr()) };
        assert!(!reference.is_null());
        unsafe { frame::Audio::wrap(reference) }
    }

    #[test]
    fn refilling_and_padding_preserve_samples_referenced_by_ffmpeg() {
        ffmpeg_next::init().unwrap();
        for layout in [Type::Packed, Type::Planar] {
            let format = format::Sample::I16(layout);
            let params = (format, ChannelLayout::STEREO, 48000);
            let mut resampler = AudioResampler::new(params, params, 16).unwrap();

            resampler.new_frame(&mut input(format, 16, 0, 0x17)).unwrap();
            let original = hold_samples(resampler.run().unwrap().unwrap());
            resampler.new_frame(&mut input(format, 16, 16, 0x2A)).unwrap();
            let replacement = resampler.run().unwrap().unwrap();
            let sample_bytes = if layout == Type::Planar { 2 } else { 4 };
            for plane in 0..original.planes() {
                assert_eq!(&original.data(plane)[..16 * sample_bytes], vec![0x17; 16 * sample_bytes]);
                assert_eq!(&replacement.data(plane)[..16 * sample_bytes], vec![0x2A; 16 * sample_bytes]);
            }

            resampler.new_frame(&mut input(format, 8, 32, 0x35)).unwrap();
            assert!(resampler.run().unwrap().is_none());
            let before_padding = hold_samples(&resampler.buffer_frame);
            let padded = resampler.flush().unwrap().unwrap();
            for plane in 0..padded.planes() {
                assert_eq!(&padded.data(plane)[..8 * sample_bytes], vec![0x35; 8 * sample_bytes]);
                assert_eq!(&padded.data(plane)[8 * sample_bytes..16 * sample_bytes], vec![0; 8 * sample_bytes]);
                assert_eq!(&before_padding.data(plane)[8 * sample_bytes..16 * sample_bytes], vec![0x2A; 8 * sample_bytes]);
            }
        }
    }
}
