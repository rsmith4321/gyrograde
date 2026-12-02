// SPDX-License-Identifier: GPL-3.0-or-later

use ffmpeg_next::{Dictionary, Error, Rational, ffi, filter, frame::Video};
use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;

const TIME_BASE: Rational = Rational(1, 1_000_000);
const SUPPORTED: &[&str] = &[
    "colorbalance",
    "colorchannelmixer",
    "colorlevels",
    "eq",
    "exposure",
    "gblur",
    "hflip",
    "hue",
    "lut",
    "lut3d",
    "lutrgb",
    "lutyuv",
    "negate",
    "unsharp",
    "vflip",
    "vibrance",
];

pub fn parse_encoder_options(text: &str) -> Result<(Dictionary<'_>, Option<String>), String> {
    let mut options = Dictionary::new();
    let mut filter = None;
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (name, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let name = name
            .strip_prefix('-')
            .filter(|name| !name.is_empty() && !name.contains(['"', '\0']))
            .ok_or_else(|| format!("Expected an encoder option, found {name:?}"))?;
        rest = tail.trim_start();
        if rest.is_empty() {
            return Err(format!("Missing value for -{name}"));
        }
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            let mut escaped = false;
            let end = quoted
                .char_indices()
                .find_map(|(index, ch)| {
                    if ch == '"' && !escaped {
                        return Some(index);
                    }
                    escaped = ch == '\\' && !escaped;
                    None
                })
                .ok_or_else(|| format!("Unclosed quoted value for -{name}"))?;
            rest = &quoted[end + 1..];
            if rest.starts_with(|ch: char| !ch.is_whitespace()) {
                return Err(format!("Expected a space after the value for -{name}"));
            }
            quoted[..end].replace("\\\"", "\"")
        } else {
            let (value, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            rest = tail;
            value.to_owned()
        };
        if value.contains('\0') {
            return Err(format!("Invalid NUL in value for -{name}"));
        }
        match name {
            "vf" | "filter:v" => {
                if value.trim().is_empty() || value.starts_with('-') {
                    return Err(format!("Missing filter chain for -{name}"));
                }
                if filter.replace(value).is_some() {
                    return Err("Use a single -vf option with comma-separated filters".into());
                }
            }
            "filter_complex" | "filter_complex_script" | "filter_script:v" => {
                return Err(format!(
                    "-{name} is unavailable. Use -vf with a single video filter chain"
                ));
            }
            "qscale:v" | "q:v" => options.set("qscale", &value),
            _ => options.set(name, &value),
        }
        rest = rest.trim_start();
    }
    Ok((options, filter))
}

struct Segment(*mut ffi::AVFilterGraphSegment);

impl Drop for Segment {
    fn drop(&mut self) {
        unsafe { ffi::avfilter_graph_segment_free(&mut self.0) };
    }
}

#[derive(Default)]
struct UnlinkedPads {
    inputs: *mut ffi::AVFilterInOut,
    outputs: *mut ffi::AVFilterInOut,
}

impl Drop for UnlinkedPads {
    fn drop(&mut self) {
        unsafe {
            ffi::avfilter_inout_free(&mut self.inputs);
            ffi::avfilter_inout_free(&mut self.outputs);
        }
    }
}

pub struct VideoFilter {
    description: String,
    graph: Option<filter::Graph>,
}

impl VideoFilter {
    pub fn new(description: String) -> Self {
        Self {
            description,
            graph: None,
        }
    }

    fn build_graph(description: &str, frame: &Video) -> Result<filter::Graph, String> {
        if description.len() > 16 * 1024 {
            return Err("The video filter chain is too long".into());
        }
        let description =
            CString::new(description).map_err(|_| "Invalid NUL in video filter chain")?;
        let mut graph = filter::Graph::new();
        let mut segment = Segment(ptr::null_mut());
        let pixel: ffi::AVPixelFormat = frame.format().into();
        let (space, range) = unsafe {
            (
                (*frame.as_ptr()).colorspace as i32,
                (*frame.as_ptr()).color_range as i32,
            )
        };
        let aspect = frame.aspect_ratio();
        let (aspect_num, aspect_den) = if aspect.numerator() > 0 && aspect.denominator() > 0 {
            (aspect.numerator(), aspect.denominator())
        } else {
            (1, 1)
        };
        let source_args = format!(
            "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={aspect_num}/{aspect_den}:colorspace={space}:range={range}",
            frame.width(),
            frame.height(),
            pixel as i32,
            TIME_BASE.numerator(),
            TIME_BASE.denominator(),
        );
        let mut source = graph
            .add(
                &filter::find("buffer").ok_or("FFmpeg buffer filter is unavailable")?,
                "input",
                &source_args,
            )
            .map_err(|err| format!("Could not configure video filter input: {err}"))?;
        let pixel_name = unsafe { ffi::av_get_pix_fmt_name(pixel).as_ref() }
            .ok_or("Unsupported video filter pixel format")?;
        let pixel_name = unsafe { CStr::from_ptr(pixel_name) }.to_string_lossy();
        let mut output_format = graph
            .add(
                &filter::find("format").ok_or("FFmpeg format filter is unavailable")?,
                "output_format",
                &format!("pix_fmts={pixel_name}"),
            )
            .map_err(|err| format!("Could not configure video filter output format: {err}"))?;
        let mut sink = graph
            .add(
                &filter::find("buffersink").ok_or("FFmpeg buffersink filter is unavailable")?,
                "output",
                "",
            )
            .map_err(|err| format!("Could not configure video filter output: {err}"))?;

        // Inspect the parsed filters before FFmpeg initializes them. Projects and presets can
        // carry these options, so sources, scripts, remote I/O and time-changing filters are excluded.
        unsafe {
            check(ffi::avfilter_graph_segment_parse(
                graph.as_mut_ptr(),
                description.as_ptr(),
                0,
                &mut segment.0,
            )).map_err(|error| format!("Could not parse the video filter chain. Check the filter names and arguments in Custom encoder options. {error}"))?;
            let parsed = &*segment.0;
            if parsed.nb_chains != 1 || !parsed.scale_sws_opts.is_null() {
                return Err("Use a single comma-separated video filter chain".into());
            }
            let chain = &**parsed.chains;
            if chain.nb_filters == 0 {
                return Err("The video filter chain is empty".into());
            }
            for index in 0..chain.nb_filters {
                let params = &**chain.filters.add(index);
                let name = CStr::from_ptr(params.filter_name).to_string_lossy();
                if !SUPPORTED.contains(&name.as_ref()) {
                    return Err(format!(
                        "Unsupported export video filter {name:?}. Supported filters: {}",
                        SUPPORTED.join(", ")
                    ));
                }
                if params.nb_inputs != 0 || params.nb_outputs != 0 {
                    return Err("Filter labels are unavailable. Use a single comma-separated video filter chain".into());
                }
                if name == "lut3d" {
                    let file = ffi::av_dict_get(params.opts, c"file".as_ptr(), ptr::null(), 0);
                    if file.is_null() {
                        return Err("The lut3d filter requires a local .cube file".into());
                    }
                    let file = CStr::from_ptr((*file).value)
                        .to_str()
                        .map_err(|_| "Invalid lut3d filename")?;
                    validate_lut_file(file)?;
                }
            }

            let mut pads = UnlinkedPads::default();
            check(ffi::avfilter_graph_segment_apply(
                segment.0,
                0,
                &mut pads.inputs,
                &mut pads.outputs,
            ))?;
            let (Some(input), Some(output)) = (pads.inputs.as_ref(), pads.outputs.as_ref()) else {
                return Err(
                    "Export video filters require one video input and one video output".into(),
                );
            };
            if !input.next.is_null() || !output.next.is_null() {
                return Err(
                    "Export video filters require one video input and one video output".into(),
                );
            }
            check(ffi::avfilter_link(
                source.as_mut_ptr(),
                0,
                input.filter_ctx,
                input.pad_idx as u32,
            ))?;
            check(ffi::avfilter_link(
                output.filter_ctx,
                output.pad_idx as u32,
                output_format.as_mut_ptr(),
                0,
            ))?;
            check(ffi::avfilter_link(
                output_format.as_mut_ptr(),
                0,
                sink.as_mut_ptr(),
                0,
            ))?;
        }
        graph
            .validate()
            .map_err(|err| format!("Could not configure video filter chain: {err}"))?;
        if sink.sink().time_base() != TIME_BASE {
            return Err("Export video filters must preserve frame timing".into());
        }
        Ok(graph)
    }

    pub fn apply(&mut self, frame: &Video) -> Result<Video, String> {
        if self.graph.is_none() {
            self.graph = Some(Self::build_graph(&self.description, frame)?);
        }
        let graph = self
            .graph
            .as_mut()
            .ok_or("The video filter graph is unavailable")?;
        let mut source = graph
            .get("input")
            .ok_or("Video filter input is unavailable")?;
        let mut sink = graph
            .get("output")
            .ok_or("Video filter output is unavailable")?;
        unsafe {
            // Stabilization and encoder buffers are reused. Give FFmpeg a reference of its own.
            check(ffi::av_buffersrc_add_frame_flags(
                source.as_mut_ptr(),
                frame.as_ptr().cast_mut(),
                ffi::AV_BUFFERSRC_FLAG_KEEP_REF as i32,
            ))?;
        }
        let mut sink = sink.sink();
        let mut output = Video::empty();
        sink.frame(&mut output)
            .map_err(|err| format!("Expected a video filter output for each input frame: {err}"))?;
        if (
            output.width(),
            output.height(),
            output.format(),
            output.pts(),
        ) != (frame.width(), frame.height(), frame.format(), frame.pts())
        {
            return Err(format!(
                "Export video filters must preserve frame size, format and timing ({}x{} {:?} at {:?}, received {}x{} {:?} at {:?})",
                frame.width(),
                frame.height(),
                frame.format(),
                frame.pts(),
                output.width(),
                output.height(),
                output.format(),
                output.pts()
            ));
        }
        match sink.frame(&mut Video::empty()) {
            Err(Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => Ok(output),
            _ => Err("Expected exactly one video filter output for each input frame".into()),
        }
    }

    pub fn finish(&mut self) -> Result<(), String> {
        let Some(graph) = self.graph.as_mut() else {
            return Ok(());
        };
        graph
            .get("input")
            .ok_or("Video filter input is unavailable")?
            .source()
            .flush()
            .map_err(|err| format!("Could not finish the video filter chain: {err}"))?;
        match graph
            .get("output")
            .ok_or("Video filter output is unavailable")?
            .sink()
            .frame(&mut Video::empty())
        {
            Err(Error::Eof) => Ok(()),
            _ => Err("The video filter chain did not preserve the number of frames".into()),
        }
    }
}

fn validate_lut_file(file: &str) -> Result<(), String> {
    let path = Path::new(file);
    if file.contains("://")
        || file.starts_with(['\\'])
        || file.starts_with("//")
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cube"))
    {
        return Err("The lut3d filter requires a local .cube file".into());
    }
    let metadata = path
        .metadata()
        .map_err(|err| format!("Could not access lut3d file {file:?}: {err}"))?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
        return Err("The lut3d filter requires a regular .cube file up to 64 MiB".into());
    }
    Ok(())
}

fn check(result: i32) -> Result<(), String> {
    if result < 0 {
        Err(format!("Video filter error: {}", Error::from(result)))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_next::format::Pixel;

    #[test]
    fn encoder_options_preserve_filter_expression_quoting_and_codec_values() {
        let expression = r"eq=gamma=1.5,lut3d=file='My LUT, 709.cube':interp=tetrahedral";
        let opts = format!(r#"-qp 0 -q:v 3 -vf "{expression}" -metadata "a \"quote\"""#);
        let (encoder, video_filter) = parse_encoder_options(&opts).unwrap();
        assert_eq!(video_filter.as_deref(), Some(expression));
        assert_eq!(encoder.get("qp"), Some("0"));
        assert_eq!(encoder.get("qscale"), Some("3"));
        assert_eq!(encoder.get("metadata"), Some("a \"quote\""));
        assert!(encoder.get("vf").is_none());
        assert!(parse_encoder_options(r#"-vf "negate" -filter:v hue"#).is_err());
        assert!(parse_encoder_options("-vf").is_err());
        assert!(parse_encoder_options("-vf -qp 0").is_err());
        assert!(parse_encoder_options("-vf \"negate").is_err());
    }

    #[test]
    fn frame_local_chain_processes_each_frame_and_drains() {
        ffmpeg_next::init().unwrap();
        let mut filter = VideoFilter::new("negate,hflip".into());
        let mut video = Video::new(Pixel::YUV420P, 16, 16);
        video.set_color_range(ffmpeg_next::color::Range::MPEG);
        for (pts, level) in [(1001, 64), (34512, 80), (68060, 96)] {
            video.set_pts(Some(pts));
            let stride = video.stride(0);
            for row in video.data_mut(0).chunks_mut(stride) {
                row[..16].fill(level);
                row[0] = level + 10;
            }
            for plane in 1..video.planes() {
                video.data_mut(plane).fill(128);
            }
            let output = filter.apply(&video).unwrap();
            assert_eq!(output.pts(), Some(pts));
            assert_eq!((output.width(), output.height()), (16, 16));
            assert_eq!(output.color_range(), video.color_range());
            assert_eq!(output.data(0)[0], 255 - level);
            assert_eq!(output.data(0)[15], 245 - level);
            assert_eq!(video.data(0)[0], level + 10);
        }
        filter.finish().unwrap();
    }

    #[test]
    fn projects_cannot_run_sources_scripts_or_time_changing_filters() {
        ffmpeg_next::init().unwrap();
        let video = Video::new(Pixel::YUV420P, 16, 16);
        for description in [
            "movie=missing.mp4",
            "fps=15",
            "sendcmd=f=commands.txt",
            "[in]negate[out]",
            "negate;hflip",
            "lut3d=file='//server/test.cube'",
        ] {
            let result = VideoFilter::new(description.into()).apply(&video);
            assert!(result.is_err(), "accepted {description}");
        }
    }
}
