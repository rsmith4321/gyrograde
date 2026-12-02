// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2022 Adrian <adrian.eddy at gmail>

use argh::FromArgs;
use cpp::*;
use gyroflow_core::*;
use std::sync::Arc;
use std::time::Instant;
use qmetaobject::QString;
use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use crate::cli_raw::{RawVideoSpec, stage_stdin};
use std::collections::HashMap;
use crate::rendering;
use crate::rendering::render_queue::*;
use indicatif::{ProgressBar, MultiProgress, ProgressState, ProgressStyle};
use gyroflow_core::filesystem::path_to_url;

cpp! {{
    struct TraitObject2 { void *data; void *vtable; };
    #include <QCoreApplication>
    #include <QFileSystemWatcher>
    #include <QTimer>
    #include <QDirIterator>
    #include <QFileInfo>
    #include <QDateTime>
    #include <QMap>
    #ifdef Q_OS_WIN
    #include <io.h>
    #else
    #include <unistd.h>
    #endif

    QCoreApplication *globalApp = nullptr;

    static bool redirect_process_stdout() {
    #ifdef Q_OS_WIN
        return _dup2(2, 1) == 0;
    #else
        return dup2(STDERR_FILENO, STDOUT_FILENO) >= 0;
    #endif
    }
}}
macro_rules! connect {
    ($obj_ptr:ident, $obj_borrowed:ident, $signal:ident, $cb:expr) => {
        qmetaobject::connect($obj_ptr, $obj_borrowed.$signal.to_cpp_representation(&*$obj_borrowed), $cb);
    };
}

/** GyroGrade, based on Gyroflow
Video stabilization using gyroscope data, with LUTs and color correction
*/
#[derive(FromArgs)]
struct Opts {
    /// input files: videos, project files, lens profiles, presets
    #[argh(positional)]
    input: Vec<String>,

    /// overwrite if output file exists, default: false
    #[argh(switch, short = 'f')]
    overwrite: bool,

    /// number of parallel renders, default: 1
    #[argh(option, short = 'j', default = "1")]
    parallel_renders: i32,

    /// when done: 1 - shut down; 2 - reboot; 3 - sleep; 4 - hibernate; 5 - logout
    #[argh(option, short = 'd', default = "0")]
    when_done: i32,

    /// output parameters, eg. "{{ 'codec': 'H.265/HEVC', 'bitrate': 150, 'use_gpu': true, 'audio': true }}"
    #[argh(option, short = 'p')]
    out_params: Option<String>,

    /// pre-LUT luma gamma, between 0.1 and 3.0, with 1.0 neutral
    #[argh(option)]
    gamma: Option<f64>,

    /// default output suffix, eg. "_stabilized"
    #[argh(option, short = 't')]
    suffix: Option<String>,

    /// synchronization parameters, eg. "{{ 'search_size': 3, 'processing_resolution': 720 }}"
    #[argh(option, short = 's')]
    sync_params: Option<String>,

    /// print progress to stdout in addition to progress bars
    #[argh(switch)]
    stdout_progress: bool,

    /// analyze the video optically before rendering and correct the motion data with it (Motion data -> Optical correction), with this strength in %, eg. 50. Files without motion data get all of their motion measured from the video
    #[argh(option)]
    optical_correction: Option<f64>,

    /// ignore the motion data in the files and measure all of the motion from the video (implies --optical-correction)
    #[argh(switch)]
    ignore_file_motion: bool,

    /// export project file instead of rendering: 1 - default project, 2 - with gyro data, 3 - with processed gyro data, 4 - video + project file
    #[argh(option, default = "0")]
    export_project: u32,

    /// export metadata instead of rendering. <type>:<path>, where type is 1 - full metadata, 2 - parsed metadata, 3 - camera data. Eg. "3:camera.json"
    #[argh(option)]
    export_metadata: Option<String>,

    /// fields to include in the exported camera metadata file. Defaults to all: "{{ 'original': {{ 'gyroscope': true, 'accelerometer': true, 'quaternion': true, 'euler_angles': true }}, 'stabilized': {{ 'quaternion': true, 'euler_angles': true }}, 'zooming': {{ 'minimal_fovs': true, 'fovs': true, 'focal_length': true }} }}"
    #[argh(option)]
    export_metadata_fields: Option<String>,

    /// export STmap instead of rendering. <type>:<folder_path>, where type is 1 - single frame, 2 - all frames. Eg. "1:C:/stmaps/"
    #[argh(option)]
    export_stmap: Option<String>,

    /// preset (file or content directly), eg. "{{ 'version': 2, 'stabilization': {{ 'fov': 1.5 }} }}"
    #[argh(option)]
    preset: Option<String>,

    /// open file in the GUI (video or project)
    #[argh(option)]
    open: Option<String>,

    /// watch folder for automated processing
    #[argh(option)]
    watch: Option<String>,

    /// gyro file path
    #[argh(option, short = 'g')]
    gyro_file: Option<String>,

    /// processing device index. By default it uses the one set in the GUI
    #[argh(option, short = 'b')]
    processing_device: Option<i32>,

    /// rendering device, specify the GPU type. Eg. "nvidia", "intel", "amd", "apple m"
    #[argh(option, short = 'r')]
    rendering_device: Option<String>,

    /// don't use gpu video decoding, default: false
    #[argh(switch)]
    no_gpu_decoding: bool,

    /// read packed planar YUV from stdin. Format: WIDTHxHEIGHT,FPS,PIX_FMT
    #[argh(option)]
    raw_stdin: Option<RawVideoSpec>,

    /// stream packed planar YUV to stdout. Format: WIDTHxHEIGHT,FPS,PIX_FMT
    #[argh(option)]
    raw_stdout: Option<RawVideoSpec>,

    /// print app version
    #[argh(switch)]
    version: bool,
}

pub fn will_run_in_console() -> bool {
    if std::env::args().len() > 1 {
        let opts: Opts = argh::from_env();
        if let Some(open) = opts.open {
            if !open.is_empty() {
                return false;
            }
        }
        return true;
    }
    false
}

static RAW_STDOUT: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

pub fn isolate_raw_stdout() -> std::io::Result<()> {
    if !has_raw_option("--raw-stdout") {
        return Ok(());
    }

    // Preserve the caller's binary stream before native libraries initialize.
    // MDK writes its startup banner directly to the process's standard output.
    #[cfg(unix)]
    let writer = {
        use std::os::fd::AsFd;
        std::fs::File::from(std::io::stdout().as_fd().try_clone_to_owned()?)
    };

    #[cfg(windows)]
    let writer = {
        use std::os::windows::io::AsHandle;
        std::fs::File::from(std::io::stdout().as_handle().try_clone_to_owned()?)
    };

    if !cpp!(unsafe [] -> bool as "bool" { return redirect_process_stdout(); }) {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(windows)]
    unsafe {
        // Update both C stdio and the Win32 handle used by Rust and native APIs.
        use windows::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
        let stderr = GetStdHandle(STD_ERROR_HANDLE).map_err(std::io::Error::other)?;
        SetStdHandle(STD_OUTPUT_HANDLE, stderr).map_err(std::io::Error::other)?;
    }

    *RAW_STDOUT.lock().unwrap() = Some(writer);
    Ok(())
}

pub(crate) fn take_raw_stdout() -> std::io::Result<std::fs::File> {
    RAW_STDOUT.lock().unwrap().take()
        .ok_or_else(|| std::io::Error::other("Raw stdout is unavailable"))
}

fn has_raw_option(option: &str) -> bool {
    std::env::args_os().skip(1).take_while(|arg| arg != "--").any(|arg| {
        arg == option || arg.to_str().and_then(|arg| arg.strip_prefix(option))
            .is_some_and(|value| value.starts_with('='))
    })
}

pub fn uses_raw_io() -> bool {
    has_raw_option("--raw-stdin") || has_raw_option("--raw-stdout")
}

fn parse_json_object(value: &str) -> Result<serde_json::Value, String> {
    let parsed: serde_json::Value = serde_json::from_str(value)
        .or_else(|_| serde_json::from_str(&value.replace('\'', "\"")))
        .map_err(|e| e.to_string())?;
    if !parsed.is_object() {
        return Err("Expected a JSON object".into());
    }
    Ok(parsed)
}

fn command_failed(error: impl std::fmt::Display) -> Option<ExitCode> {
    log::error!("{error}");
    Some(ExitCode::FAILURE)
}

fn progress_message(to_stderr: bool, message: std::fmt::Arguments<'_>) {
    if to_stderr {
        eprintln!("{message}");
    } else {
        println!("{message}");
    }
}

pub fn run(open_file: &mut String, open_preset: &mut String) -> Option<ExitCode> {
    if std::env::args().len() > 1 {
        let opts: Opts = argh::from_env();
        if opts.gamma.is_some_and(|gamma| !(0.1..=3.0).contains(&gamma)) {
            return command_failed("Luma gamma must be between 0.1 and 3.0.");
        }

        let raw_mode = opts.raw_stdin.is_some() || opts.raw_stdout.is_some();
        if raw_mode && (opts.watch.is_some() || opts.open.is_some() || opts.export_project != 0 ||
            opts.export_metadata.is_some() || opts.export_stmap.is_some() || opts.when_done != 0 ||
            opts.parallel_renders != 1 || opts.version) {
            return command_failed("Raw video I/O requires one render job. It cannot watch a folder, run another command, or perform a shutdown action.");
        }
        if opts.version {
            println!("GyroGrade v{}", crate::util::get_version());
            return Some(ExitCode::SUCCESS);
        }

        let draw_target = || if raw_mode {
            indicatif::ProgressDrawTarget::stderr()
        } else {
            indicatif::ProgressDrawTarget::stdout()
        };
        let command_error = Cell::new(false);
        let rendered = Cell::new(false);

        let absolute_paths: Vec<String> = opts.input.iter().map(|file| {
            let path = std::path::PathBuf::from(file);
            if path.is_relative() {
                std::fs::canonicalize(&path).unwrap_or_else(|_| path).to_string_lossy().to_string()
            } else {
                file.clone()
            }
        }).collect();

        let (mut videos, mut lens_profiles, mut presets) = detect_types(&absolute_paths);
        if let Some(mut preset) = opts.preset {
            if !preset.is_empty() {
                if preset.starts_with('{') {
                    match parse_json_object(&preset) {
                        Ok(value) => preset = value.to_string(),
                        Err(e) => return command_failed(format!("Invalid preset JSON: {e}")),
                    }
                }
                *open_preset = if preset.starts_with('{') {
                    preset.clone()
                } else {
                    std::fs::read_to_string(std::fs::canonicalize(&preset).unwrap_or_else(|_| preset.clone().into()).to_string_lossy().to_string()).unwrap_or_default()
                };
                presets.push(preset);
            }
        }

        if let Some(open) = opts.open {
            if !open.is_empty() {
                let path = std::path::PathBuf::from(&open);
                *open_file = if path.is_relative() {
                    std::fs::canonicalize(&path).unwrap_or_else(|_| path).to_string_lossy().to_string()
                } else {
                    open
                };
                return None;
            }
        }

        if opts.raw_stdin.is_some() {
            if !videos.is_empty() || lens_profiles.len() != 1 {
                return command_failed("--raw-stdin requires one positional lens profile JSON and no input video or project.");
            }
            if opts.gyro_file.as_deref().is_none_or(|path| !std::path::Path::new(path).is_file()) {
                return command_failed("--raw-stdin requires an existing external motion log with --gyro-file.");
            }
        } else if opts.raw_stdout.is_some() && videos.len() != 1 {
            return command_failed("--raw-stdout requires one input video or project.");
        }
        for file in videos.iter().chain(lens_profiles.iter()) {
            if !std::path::Path::new(&file).exists() {
                return command_failed(format!("File {file} doesn't exist."));
            }
        }
        // Keep the spool alive until the queue and its worker finish.
        let _raw_input = if let Some(spec) = opts.raw_stdin.as_ref() {
            let directory = match tempfile::tempdir() {
                Ok(directory) => directory,
                Err(e) => return command_failed(format!("Could not create temporary storage for raw stdin: {e}")),
            };
            let path = directory.path().join("stdin.y4m");
            if let Err(e) = stage_stdin(spec, &path) {
                return command_failed(format!("Could not read raw stdin: {e}"));
            }
            videos.push(path.to_string_lossy().into_owned());
            Some(directory)
        } else {
            None
        };
        let mut watching = opts.watch.as_ref().map(|x| !x.is_empty()).unwrap_or_default();

        if !watching {
            if lens_profiles.len() > 1 {
                return command_failed("More than one lens profile.");
            }
            if videos.is_empty() {
                return command_failed("No videos provided.");
            }

            log::info!("Videos: {:?}", videos);
            if !lens_profiles.is_empty() { log::info!("Lens profiles: {:?}", lens_profiles); }
            if !presets.is_empty() { log::info!("Presets: {:?}", presets); }
        }

        let m = MultiProgress::new();
        m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
        let sty = ProgressStyle::with_template("[{bar:50.cyan/blue}] {pos:>5}/{len:5} {eta:11} {prefix:.magenta}\x1B[37;1m{msg}\x1B[0m")
            .unwrap()
            .with_key("eta", |state: &ProgressState, w: &mut dyn std::fmt::Write| write!(w, "ETA {:.1}s", state.eta().as_secs_f64()).unwrap())
            .progress_chars("#>-");

        // let spinner = ["⠋","⠙","⠹","⠸","⠼","⠴","⠦","⠧","⠇","⠏"];
        // let spinner = ["◜","◠","◝","◞","◡","◟"];
        let spinner = [
            "⢀⠀","⡀⠀","⠄⠀","⢂⠀","⡂⠀","⠅⠀","⢃⠀","⡃⠀","⠍⠀","⢋⠀","⡋⠀","⠍⠁","⢋⠁","⡋⠁","⠍⠉","⠋⠉","⠋⠉","⠉⠙","⠉⠙","⠉⠩","⠈⢙","⠈⡙","⢈⠩","⡀⢙","⠄⡙","⢂⠩","⡂⢘","⠅⡘",
            "⢃⠨","⡃⢐","⠍⡐","⢋⠠","⡋⢀","⠍⡁","⢋⠁","⡋⠁","⠍⠉","⠋⠉","⠋⠉","⠉⠙","⠉⠙","⠉⠩","⠈⢙","⠈⡙","⠈⠩","⠀⢙","⠀⡙","⠀⠩","⠀⢘","⠀⡘","⠀⠨","⠀⢐","⠀⡐","⠀⠠","⠀⢀","⠀⡀"
        ];

        let pbh0 = m.add(ProgressBar::new(1)); pbh0.set_style(ProgressStyle::with_template("{msg}").unwrap()); pbh0.set_message(" ");
        let pbh = m.add(ProgressBar::new(1)); pbh.set_style(ProgressStyle::with_template("{spinner:.green} {msg:73} Elapsed: {elapsed_precise}").unwrap().tick_strings(&spinner)); pbh.set_message("Queue"); pbh.enable_steady_tick(std::time::Duration::from_millis(70));

        log::set_max_level(log::LevelFilter::Info);

        let time = Instant::now();
        let mut queue_printed = false;

        let stab = Arc::new(StabilizationManager::default());
        stab.lens_profile_db.write().load_all();

        let mut queue = RenderQueue::new(stab.clone());
        queue.cli_gamma = opts.gamma.map(LumaGamma);
        queue.raw_stdout = opts.raw_stdout.is_some();

        rendering::init_log();
        if let Some((name, _list_name)) = gyroflow_core::gpu::initialize_contexts() {
            rendering::set_gpu_type_from_name(&name);
        }
        let mut additional_data = setup_defaults(&stab, &mut queue);
        if let Some(suffix) = opts.suffix {
            queue.default_suffix = QString::from(suffix);
        }
        if opts.no_gpu_decoding {
            stab.set_gpu_decoding(false);
        }

        if let Some(rendering_device) = opts.rendering_device {
            rendering::set_gpu_type_from_name(&rendering_device);
        } else if let Some(rendering_device) = settings::try_get("renderingDevice") {
            rendering::set_gpu_type_from_name(&rendering_device.as_str().unwrap_or_default());
        }


        if opts.raw_stdin.is_some() {
            let directory = match std::env::current_dir() {
                Ok(directory) => directory,
                Err(e) => return command_failed(format!("Could not determine the output folder: {e}")),
            };
            additional_data["output"]["output_folder"] = path_to_url(&directory.to_string_lossy()).into();
        }

        let explicit_output = if let Some(outp) = opts.out_params {
            let value = match parse_json_object(&outp) {
                Ok(value) => value,
                Err(e) => return command_failed(format!("Invalid output settings JSON: {e}")),
            };
            gyroflow_core::util::merge_json(additional_data.get_mut("output").unwrap(), &value);
            // The queue reapplies project/preset output settings. Raw export must
            // honor an explicit CLI filter or grade for project input, too.
            if raw_mode {
                Some(value)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(x) = opts.sync_params {
            let value = match parse_json_object(&x) {
                Ok(value) => value,
                Err(e) => return command_failed(format!("Invalid sync settings JSON: {e}")),
            };
            gyroflow_core::util::merge_json(additional_data.get_mut("synchronization").unwrap(), &value);
        } else if let Some(preset) = presets.first() {
            let content = if preset.starts_with('{') { preset.clone() } else { match std::fs::read_to_string(preset) {
                Ok(content) => content,
                Err(e) => return command_failed(format!("Could not read preset {preset}: {e}")),
            } };
            if let Ok(parsed_preset) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(sync) = parsed_preset.get("synchronization") {
                    gyroflow_core::util::merge_json(additional_data.get_mut("synchronization").unwrap(), sync);
                }
            }
        }

        if opts.optical_correction.is_some() || opts.ignore_file_motion {
            // In the synchronization settings: they reach every job like autosync's, and presets can have them too
            let sync = additional_data.get_mut("synchronization").unwrap();
            sync["do_optical_correction"] = true.into();
            if let Some(strength) = opts.optical_correction {
                sync["optical_correction_strength"] = (strength / 100.0).clamp(0.0, 1.0).into();
            }
            if opts.ignore_file_motion {
                sync["ignore_file_motion"] = true.into();
            }
        }

        let export_metadata_fields = serde_json::from_str(
            &opts.export_metadata_fields.unwrap_or(
                "{ 'original':   { 'quaternion': true, 'euler_angles': true, 'gyroscope': true, 'accelerometer': true },
                   'stabilized': { 'quaternion': true, 'euler_angles': true },
                   'zooming':    { 'minimal_fovs': true, 'fovs': true, 'focal_length': true } }".into()
            ).replace('\'', "\"")
        ).expect("Invalid json");

        queue.set_parallel_renders(opts.parallel_renders.max(1));
        queue.set_when_done(opts.when_done);
        let suffix = format!("{}.", queue.default_suffix);

        if opts.export_project > 0 {
            queue.export_project = opts.export_project;
        }
        if let Some(export_metadata) = opts.export_metadata {
            if !export_metadata.is_empty() {
                if let Some((opt, path)) = export_metadata.split_once(':') {
                    if let Ok(opt) = opt.parse::<usize>() {
                        if !path.is_empty() {
                            queue.export_metadata = Some((opt, path.to_string(), export_metadata_fields));
                        }
                    }
                }
            }
        }
        if let Some(export_stmap) = opts.export_stmap {
            if !export_stmap.is_empty() {
                if let Some((opt, path)) = export_stmap.split_once(':') {
                    if let Ok(opt) = opt.parse::<usize>() {
                        if !path.is_empty() {
                            queue.export_stmap = Some((opt, path.to_string()));
                        }
                    }
                }
            }
        }

        let mut pbs = HashMap::<u32, ProgressBar>::new();

        let queue = RefCell::new(queue);
        let queue_ptr = unsafe { qmetaobject::QObjectPinned::new(&queue).get_or_create_cpp_object() };

        if let Some(watch) = opts.watch {
            if let Err(e) = watch_folder(watch, |path| {
                if !path.contains(&suffix) {
                    log::info!("New file detected: {}", path);
                    let extensions = [ "mp4", "mov", "mxf", "mkv", "webm", "insv", "gyroflow", "png", "exr", "dng", "braw" ];
                    let ext = std::path::Path::new(&path).extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                    if extensions.contains(&ext.as_str()) {
                        let queue = unsafe { &mut *queue.as_ptr() };
                        let additional_data2 = additional_data.to_string();
                        qmetaobject::single_shot(std::time::Duration::from_millis(1), move || {
                            queue.add_file(path_to_url(&path), String::new(), additional_data2.clone());
                        });
                    }
                }
            }) {
                // Nothing is being watched and nothing was queued, so the event loop would just hang forever
                return command_failed(e);
            }
            watching = true;
        }

        unsafe {
            let q = queue.borrow();
            connect!(queue_ptr, q, status_changed, || {
                let queue = &mut *queue.as_ptr();
                // log::info!("Status: {}", q.status.to_string());

                if !watching && queue.status.to_string() == "stopped" && queue.get_pending_count() == 0 && queue.get_active_render_count() == 0 && queue.jobs_added.is_empty() {
                    cpp!(unsafe [] { qApp->quit(); });
                }
            });
            connect!(queue_ptr, q, render_progress, |job_id: &u32, _progress: &f64, current_frame: &usize, total_frames: &usize, finished: &bool, _start_time: &f64, _is_conversion: &bool| {
                let Some(pb) = pbs.get(job_id) else { return; };
                let queue = &mut *queue.as_ptr();
                let qi = queue.queue.borrow();
                // Frame totals may be estimates; only the queue completion
                // signal establishes that rendering has finished.
                if *finished {
                    let ok = qi.iter().any(|item| item.job_id == *job_id && item.get_status() == &JobStatus::Finished);
                    if ok {
                        rendered.set(true);
                        pb.set_message(format!("\x1B[1;32m{}\x1B[0m", pb.message())); // Green
                        if opts.stdout_progress {
                            progress_message(raw_mode, format_args!("[{:08x}] Rendering completed: {}", job_id, pb.message()));
                        }
                    } else {
                        command_error.set(true);
                        pb.set_message(format!("\x1B[1;31m{}\x1B[0m", pb.message())); // Red
                        if opts.stdout_progress {
                            progress_message(raw_mode, format_args!("[{:08x}] Rendering failed: {}", job_id, pb.message()));
                        }
                    }
                    m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
                } else if *current_frame > 0 && m.is_hidden() {
                    pbh.set_message("Rendering:");

                    if !queue_printed {
                        log::info!("Queue:");
                        for item in qi.iter() {
                            log::info!("- [{:08x}] {} -> {}, {}, Frames: {}, Status: {:?} {}", item.job_id, item.input_file, item.display_output_path, item.export_settings, item.total_frames, item.get_status(), item.error_string);
                        }
                        queue_printed = true;
                    }

                    for item in qi.iter() {
                        if let Some(pb2) = pbs.get(&item.job_id) {
                            pb2.set_position(item.current_frame);
                            pb2.set_length(item.total_frames);
                        }
                    }
                    m.set_draw_target(draw_target());
                }

                if opts.stdout_progress && *current_frame > 0 && *total_frames > 0 {
                    let Some(pb) = pbs.get(job_id) else { return; };
                    let eta = pb.eta();
                    progress_message(raw_mode, format_args!("[{:08x}] Rendering progress: {}/{} frames ({:.1}%) ETA {:.1}s", job_id, current_frame, total_frames, (*current_frame as f64 / *total_frames as f64) * 100.0, eta.as_secs_f64()));
                }

                pb.set_length(*total_frames as u64);
                pb.set_position(*current_frame as u64);
            });
            connect!(queue_ptr, q, processing_progress, |job_id: &u32, progress: &f64| {
                let mut any_other_in_progress = false;
                {
                    let queue = &mut *queue.as_ptr();
                    let qi = queue.queue.borrow();
                    for item in qi.iter() {
                        if item.job_id != *job_id && item.processing_progress > 0.0 && item.processing_progress < 1.0 {
                            any_other_in_progress = true;
                            break;
                        }
                    }
                }

                if *progress == 1.0 && !m.is_hidden() && !any_other_in_progress {
                    m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
                    if opts.stdout_progress {
                        progress_message(raw_mode, format_args!("[{:08x}] Synchronization completed", job_id));
                    }
                } else if *progress > 0.01 && *progress < 1.0 && m.is_hidden() {
                    pbh.set_message("Synchronizing:");
                    m.set_draw_target(draw_target());
                }

                if opts.stdout_progress && *progress > 0.01 && *progress < 1.0 {
                    progress_message(raw_mode, format_args!("[{:08x}] Synchronization progress: {:.1}%", job_id, progress * 100.0));
                }

                let Some(pb) = pbs.get(job_id) else { return; };
                if *progress < 0.999 {
                    pb.set_length(100);
                    pb.set_position((*progress * 100.0).round() as u64);
                }
            });
            connect!(queue_ptr, q, convert_format, |job_id: &u32, format: &QString, supported: &QString, _candidate: &QString| {
                command_error.set(true);
                log::error!("[{:08x}] Pixel format {} is not supported. Supported are: {}", job_id, format.to_string(), supported.to_string());
            });
            connect!(queue_ptr, q, error, |job_id: &u32, text: &QString, arg: &QString, _callback: &QString| {
                if opts.overwrite && text.to_string().starts_with("file_exists:") {
                    let queue = &mut *queue.as_ptr();
                    queue.approve_overwrite(*job_id);
                    log::warn!("[{:08x}] File exists, overwriting: {}", job_id, text.to_string().strip_prefix("file_exists:").unwrap());
                    return;
                }
                command_error.set(true);
                log::error!("[{:08x}] Error: {}", job_id, text.to_string().replace("%1", &arg.to_string()));
            });
            connect!(queue_ptr, q, added, |job_id: &u32| {
                let queue = &mut *queue.as_ptr();
                let fname = queue.get_job_output_filename(*job_id).to_string();

                if let Some(stab) = queue.get_stab_for_job(*job_id) {
                    if let Some(processing_device) = opts.processing_device {
                        stab.set_device(processing_device as i32);
                    } else if let Some(processing_device) = settings::try_get("processingDeviceIndex").and_then(|x| x.as_u64()) {
                        stab.set_device(processing_device as i32);
                    }
                }

                //log::info!("[{:08x}] Job added: {}", job_id, fname);
                let pb = m.add(ProgressBar::new(1));
                pb.set_style(sty.clone());
                pb.set_message(fname);
                pbs.insert(*job_id, pb);
            });
            connect!(queue_ptr, q, processing_done, |job_id: &u32, by_preset: &bool| {
                let queue = &mut *queue.as_ptr();

                // A file that failed to load never made it into the queue, it only needs to be released below,
                // otherwise a single unreadable file would stall the whole queue forever
                if let Some(stab) = queue.get_stab_for_job(*job_id) {
                    log::info!("[{:08x}] Processing done", job_id);

                    if let Some(file) = lens_profiles.first() {
                        // Apply lens profile
                        log::info!("Loading lens profile {}", file);
                        if let Err(e) = stab.load_lens_profile(file) {
                            let message = format!("Could not load lens profile {file}: {e}");
                            log::error!("{message}");
                            command_error.set(true);
                            queue.set_error_string(*job_id, QString::from(message));
                        } else {
                            stab.recompute_blocking();
                        }
                    }

                    let fname = queue.get_job_output_filename(*job_id).to_string();
                    if let Some(pb) = pbs.get(job_id) { pb.set_message(fname); }
                }

                queue.jobs_added.remove(job_id);

                let mut applying_preset = false;

                if queue.jobs_added.is_empty() {
                    // All jobs added and completed processing

                    if !by_preset && queue.get_pending_count() > 0 {
                        // Apply presets
                        for preset in &presets {
                            log::info!("Applying preset {}", preset);
                            if preset.starts_with('{') {
                                queue.apply_to_all(preset.clone(), additional_data.to_string(), 0);
                                applying_preset = true;
                            } else if let Ok(data) = std::fs::read_to_string(preset) {
                                queue.apply_to_all(data, additional_data.to_string(), 0);
                                applying_preset = true;
                            }
                        }
                    }
                    if !watching {
                        lens_profiles.clear(); // Apply lens profiles only once
                        presets.clear();
                    }

                    if !applying_preset {
                        if raw_mode && !command_error.get() && queue.get_pending_count() > 0 {
                            if let Err(message) = queue.configure_raw_io(*job_id, opts.raw_stdin.is_some(), opts.raw_stdout.as_ref(), explicit_output.as_ref()) {
                                log::error!("{message}");
                                command_error.set(true);
                                queue.set_error_string(*job_id, QString::from(message));
                            }
                        }
                        qmetaobject::single_shot(std::time::Duration::from_millis(500), move || {
                            queue.start(); // Start the rendering queue
                        });
                    }
                }
            });
        }

        if !watching {
            let mut queue = queue.borrow_mut();
            let gyro_file = opts.gyro_file.map(|file| {
                let path = std::path::PathBuf::from(&file);
                if path.is_relative() {
                    std::fs::canonicalize(&path).unwrap_or_else(|_| path).to_string_lossy().to_string()
                } else {
                    file.clone()
                }
            }).unwrap_or_default();
            for file in &videos {
                queue.add_file(path_to_url(file), path_to_url(&gyro_file), additional_data.to_string());
            }
            if queue.jobs_added.is_empty() {
                // Nothing was queued, so `processing_done` will never fire, the queue would never start and the event loop would hang forever
                return command_failed("None of the input files could be added to the render queue.");
            }
        }

        // Run the event loop
        cpp!(unsafe [] {
            int argc = 0;
            if (!globalApp) globalApp = new QCoreApplication(argc, nullptr);
            globalApp->exec();
            delete globalApp;
        });

        log::info!("Done in {:.3}s", time.elapsed().as_millis() as f64 / 1000.0);

        return Some(if command_error.get() || !rendered.get() {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }

    None
}

fn detect_types(all_files: &[String]) -> (Vec<String>, Vec<String>, Vec<String>) { // -> Videos/projects, lens profiles, presets
    let mut videos = Vec::new();
    let mut lens_profiles = Vec::new();
    let mut presets = Vec::new();
    for file in all_files {
        if file.ends_with(".json") { // Lens profile
            lens_profiles.push(file.clone());
        } else if file.ends_with(".gyroflow") {
            let video_path = || -> Option<String> {
                let data = std::fs::read(file).ok()?;
                let obj: serde_json::Value = serde_json::from_slice(&data).ok()?;
                Some(obj.get("videofile")?.as_str()?.to_string())
            }().unwrap_or_default();

            if video_path.is_empty() { // It's a preset
                presets.push(file.clone());
            } else {
                videos.push(file.clone());
            }
        } else {
            videos.push(file.clone());
        }
    }
    (videos, lens_profiles, presets)
}

fn setup_defaults(stab: &Arc<StabilizationManager>, queue: &mut RenderQueue) -> serde_json::Value {
    use gyroflow_core::settings;
    let codecs = [
        "H.264/AVC",
        "H.265/HEVC",
        "ProRes",
        "DNxHD",
        "CineForm",
        "EXR Sequence",
        "PNG Sequence",
        "AV1",
    ];

    // Default settings - project file will override this

    match settings::get_u64("croppingMode", 1) {
        0 => stab.set_adaptive_zoom(0.0), // No zooming
        1 => stab.set_adaptive_zoom(settings::get_f64("adaptiveZoom", 4.0)),
        2 => stab.set_adaptive_zoom(-1.0), // Static zoom
        _ => { }
    }
    stab.set_lens_correction_amount(settings::get_f64("correctionAmount", 1.0));
    let smoothing_method = settings::get_u64("smoothingMethod", 1) as usize;
    let smoothing_method_prefix = format!("smoothing-{}-", smoothing_method);
    stab.set_smoothing_method(smoothing_method);
    for (k, v) in gyroflow_core::settings::get_all() {
        if k.starts_with(&smoothing_method_prefix) {
            if let Some(v) = v.as_f64() {
                stab.set_smoothing_param(k.strip_prefix(&smoothing_method_prefix).unwrap(), v);
            }
        }
    }

    // TODO: set more params from `settings`

    stab.set_gpu_decoding(settings::get_bool("gpudecode", true));

    queue.default_suffix = QString::from(settings::get_str("defaultSuffix", "_stabilized"));

    let codec = (settings::get_u64("defaultCodec", 0) as usize).min(codecs.len() - 1);
    let codec_name = codecs[codec];

    let audio_codecs = ["AAC", "PCM (s16le)", "PCM (s16be)", "PCM (s24le)", "PCM (s24be)"];
    let interpolations = ["Bilinear", "Bicubic", "Lanczos4", "EWA: RobidouxSharp", "EWA: Robidoux", "EWA: Mitchell", "EWA: Catmull-Rom"];

    // Sync and export settings
    serde_json::json!({
        "output": {
            "codec":          codec_name,
            "codec_options":  "",
            // "output_path":    "C:/test.mp4",
            // "output_width":   3840,
            // "output_height":  2160,
            // "bitrate":        150,
            "use_gpu":        settings::get_u64(&format!("exportGpu-{}", codec), 1) > 0,
            "audio":          settings::get_bool("exportAudio", true),
            "pixel_format":   "",

            // Advanced
            "encoder_options":       settings::get_str(&format!("encoderOptions-{}", codec), ""),
            "metadata":              { "comment": settings::get_str("metadataComment", "") },
            "keyframe_distance":     settings::get_u64("keyframeDistance", 1),
            "preserve_other_tracks": settings::get_bool("preserveOtherTracks", false),
            "pad_with_black":        settings::get_bool("padWithBlack", false),
            "export_trims_separately":settings::get_bool("exportTrimsSeparately", false),
            "audio_codec":           audio_codecs.get(settings::get_u64("audioCodec", 0) as usize).unwrap_or(&"AAC"),
            "interpolation":         interpolations.get(settings::get_u64("interpolationMethod", 2) as usize).unwrap_or(&"Lanczos4"),
        },
        "synchronization": {
            "initial_offset":     0,
            "initial_offset_inv": false,
            "search_size":        5,
            "calc_initial_fast":  false,
            "max_sync_points":    5,
            "every_nth_frame":    1,
            "time_per_syncpoint": 1,
            "of_method":          2,
            "offset_method":      2,
            "auto_sync_points":   true,
        }
    })
}

// TODO: replace with `notify` crate
fn watch_folder<F: FnMut(String)>(path: String, cb: F) -> Result<(), String> {
    if path.is_empty() { return Err("The watch folder path is empty.".to_string()); }
    match std::fs::metadata(&path) {
        Err(e) => { return Err(format!("Unable to access the watch folder {}: {}", path, e)); },
        Ok(md) if !md.is_dir() => { return Err(format!("The watch path is not a folder: {}", path)); },
        Ok(_) => { }
    }

    let path_q = QString::from(path.as_str());
    let func: Box<dyn FnMut(String)> = Box::new(cb);
    let cb_ptr = Box::into_raw(func);
    let watched_count = cpp!(unsafe [path_q as "QString", cb_ptr as "TraitObject2"] -> i32 as "int" {
        int argc = 0;
        if (!globalApp) globalApp = new QCoreApplication(argc, nullptr);

        auto w = new QFileSystemWatcher();
        auto existing = new QStringList();
        // A file is only complete once its size stopped changing for a few consecutive checks and
        // nothing wrote to it for a while - otherwise a file that is still being copied into the
        // watched folder gets picked up half written
        auto paths = new QMap<QString, QMap<QString, QPair<qint64, int> > >();
        auto t = new QTimer();
        QObject::connect(t, &QTimer::timeout, [=] {
            const int stableChecks = 2; // consecutive checks (1s apart) with an unchanged size
            const int minAgeSecs = 3;   // and nothing written to the file for at least this long
            bool anyWatching = false;
            for (const auto &file : paths->keys()) {
                auto &paths2 = (*paths)[file];
                for (const auto &path : paths2.keys()) {
                    anyWatching = true;
                    QFile f(path);
                    if (f.open(QFile::ReadOnly)) {
                        auto size = f.size();
                        f.close();
                        // Negative if the timestamp is in the future, eg. clock skew on a network share
                        auto age = QFileInfo(path).lastModified().secsTo(QDateTime::currentDateTime());
                        auto entry = paths2.value(path);
                        if (entry.first != size) {
                            entry = QPair<qint64, int>(size, 0); // Still being written to
                        } else if (size > 0 && (age >= minAgeSecs || age < 0)) {
                            entry.second++;
                        }
                        if (entry.second >= stableChecks) {
                            rust!(Rust_Gyroflow_cli_watch [cb_ptr: *mut dyn FnMut(String) as "TraitObject2", path: QString as "QString"] {
                                let mut cb = unsafe { Box::from_raw(cb_ptr) };
                                cb(path.to_string());
                                let _ = Box::into_raw(cb); // leak again so it doesn't get deleted here
                            });

                            existing->append(path);
                            paths2.remove(path);
                        } else {
                            paths2[path] = entry;
                        }
                    }
                }
            }
            if (!anyWatching) {
                t->stop();
            }
        });

        int failedCount = 0;
        // The root folder itself, QDirIterator only reports its contents
        if (!w->addPath(QFileInfo(path_q).absoluteFilePath())) failedCount++;

        QDirIterator it(path_q, QDirIterator::Subdirectories);
        while (it.hasNext()) {
            it.next();
            auto i = it.fileInfo();
            // "." would be the already added parent folder, and addPath fails on duplicates
            if (i.fileName() == "." || i.fileName() == "..") continue;
            if (i.isDir() && !w->addPath(i.absoluteFilePath())) failedCount++;
            if (i.isFile()) existing->append(i.absoluteFilePath());
        }
        QObject::connect(w, &QFileSystemWatcher::directoryChanged, [=](const QString &file) {
            auto &paths2 = (*paths)[file];

            QStringList watchedDirs; // Filled lazily, only to tell "already watched" apart from an actual failure
            for (const auto &i : QDir(file).entryInfoList(QDir::NoDotAndDotDot | QDir::AllEntries | QDir::Readable)) {
                if (i.fileName() == "..") continue;
                if (i.isDir() && !w->addPath(i.absoluteFilePath())) {
                    if (watchedDirs.isEmpty()) watchedDirs = w->directories();
                    QString failedPath = i.absoluteFilePath();
                    if (!watchedDirs.contains(failedPath)) {
                        rust!(Rust_Gyroflow_cli_watch_subfolder_failed [failedPath: QString as "QString"] {
                            log::warn!("Unable to watch the new subfolder {}, files added there will be ignored.", failedPath.to_string());
                        });
                    }
                }
                if (i.isFile() && !existing->contains(i.absoluteFilePath()))
                    paths2.insert(i.absoluteFilePath(), QPair<qint64, int>(0, 0));
            }
            if (w->directories().isEmpty()) {
                rust!(Rust_Gyroflow_cli_watch_gone [path_q: QString as "QString"] {
                    log::error!("{} is not being watched anymore (deleted or unmounted?), no new files will be processed.", path_q.to_string());
                });
            }
            t->start(1000);
        });

        if (failedCount > 0) {
            rust!(Rust_Gyroflow_cli_watch_partial [failedCount: i32 as "int"] {
                log::warn!("{} subfolder(s) couldn't be watched, files added there will be ignored.{}", failedCount,
                    if cfg!(target_os = "linux") { " You may need to increase `fs.inotify.max_user_watches`." } else { "" });
            });
        }

        int count = (int)w->directories().size();
        if (count == 0) {
            // Nothing references the Rust callback anymore after this, so the caller can safely take it back
            delete t;
            delete w;
            delete existing;
            delete paths;
        }
        return count;
    });

    if watched_count <= 0 {
        drop(unsafe { Box::from_raw(cb_ptr) }); // The C++ side was torn down, don't leak the callback
        return Err(format!("Unable to watch the folder {}. It may be inaccessible, or the system limit of watched folders was reached.", path));
    }

    log::info!("Watching {} folder(s) in {}, waiting for new files...", watched_count, path);
    Ok(())
}
