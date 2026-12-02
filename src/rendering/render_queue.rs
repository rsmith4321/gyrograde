// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2022 Adrian <adrian.eddy at gmail>

use qmetaobject::*;

use crate::{ core, rendering, util };
use super::{output_names, queued_color, queued_project};
use crate::core::StabilizationManager;
use core::filesystem;
use core::stabilization_params::ReadoutDirection;
use std::sync::{ Arc, atomic::{ AtomicBool, AtomicUsize, Ordering::SeqCst } };
use std::cell::RefCell;
use std::collections::{ HashMap, HashSet };
use parking_lot::RwLock;

#[derive(Default, Clone, SimpleListItem, Debug)]
pub struct RenderQueueItem {
    pub job_id: u32,
    pub input_file: QString,
    pub input_filename: QString,
    pub output_filename: QString,
    pub output_folder: QString,
    pub display_output_path: QString,
    pub export_settings: QString,
    pub thumbnail_url: QString,
    pub current_frame: u64,
    pub start_timestamp_frame: u64,
    pub total_frames: u64,
    pub start_timestamp: u64,
    pub start_timestamp2: u64,
    pub end_timestamp: u64,
    pub error_string: QString,
    pub processing_progress: f64,

    frame_times: std::collections::VecDeque<(u64, u64)>,

    status: JobStatus
}
impl RenderQueueItem {
    pub fn get_status(&self) -> &JobStatus { &self.status }
}

// Queue references use app-scoped bookmarks because the queue is stored in app settings.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn create_queue_bookmark(url: &str) -> Option<String> { Some(filesystem::apple::create_bookmark(url, false, None)) }
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn resolve_queue_bookmark(bookmark: &str) -> Option<String> { Some(filesystem::apple::resolve_bookmark(bookmark, None).0) }
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn create_queue_bookmark(_url: &str) -> Option<String> { None }
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn resolve_queue_bookmark(_bookmark: &str) -> Option<String> { None }

pub(crate) fn queued_snapshot_project_file(project: &serde_json::Value) -> Option<String> {
    queued_project::project_file(project, resolve_queue_bookmark).filter(|url| filesystem::exists(url))
}

/// A legacy project imported for the queue's Edit, with saved color laid over its output
pub(crate) fn with_queued_color(project: serde_json::Value, queued_color: Option<&serde_json::Value>) -> serde_json::Value {
    queued_color::restore_project(project, queued_color, resolve_queue_bookmark)
}

#[derive(Default, Clone, Debug, Eq, PartialEq)]
pub enum JobStatus {
    #[default]
    Queued,
    Rendering,
    Finished,
    Error
}
struct Job {
    queue_index: usize,
    render_options: RenderOptions,
    additional_data: String,
    cancel_flag: Arc<AtomicBool>,
    project_data: Option<String>,
    stab: Arc<StabilizationManager>
}

#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RenderMetadata {
    pub comment: String,
}

#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RenderOptions {
    pub codec: String,
    pub codec_options: String,
    pub output_folder: String,
    pub output_filename: String,
    pub output_width: usize,
    pub output_height: usize,
    pub input_filename: String,
    pub input_url: String,
    pub bitrate: f64,
    pub use_gpu: bool,
    pub audio: bool,
    pub pixel_format: String,
    #[serde(skip)]
    pub overwrite_existing_output: bool,
    pub lut_url: String,
    pub gamma: LumaGamma,
    pub brightness: f64,
    pub contrast: f64,
    pub shadows: f64,
    pub highlights: f64,
    pub exposure: f64,
    pub saturation: f64,
    pub warmth: f64,
    pub tint: f64,

    // Advanced
    pub encoder_options: String,
    pub metadata: RenderMetadata,
    pub keyframe_distance: f64,
    pub preserve_other_tracks: bool,
    pub pad_with_black: bool,
    pub export_trims_separately: bool,
    pub audio_codec: String,
    pub interpolation: String,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct LumaGamma(pub f64);

impl Default for LumaGamma {
    fn default() -> Self { Self(1.0) }
}

impl RenderOptions {
    pub fn settings_string(&self, fps: f64) -> String {
        let codec_info = match self.codec.as_ref() {
            "H.264/AVC" | "H.265/HEVC" | "AV1" => format!("{} {:.0} Mbps", self.codec, self.bitrate),
            "DNxHD" => self.codec_options.clone(),
            "ProRes" => format!("{} {}", self.codec, self.codec_options),
            _ => self.codec.clone()
        };

        format!("{}x{} {:.3}fps | {}", self.output_width, self.output_height, fps, codec_info)
    }

    pub fn get_metadata_dict(&self) -> ffmpeg_next::Dictionary<'_> {
        let mut metadata = ffmpeg_next::Dictionary::new();
        let mut comment = format!("Original filename: {}\n{}", self.input_filename, self.metadata.comment);
        if !self.lut_url.is_empty() {
            let name = filesystem::get_filename(&self.lut_url).replace(['\r', '\n'], " ");
            comment.push_str(&format!("\nGyroflow export LUT applied: {name}"));
        }
        if self.brightness != 0.0 || self.contrast != 0.0 {
            comment.push_str(&format!("\nGyroflow color adjustments: brightness {:+.0}%, contrast {:+.0}%", self.brightness * 100.0, self.contrast * 100.0));
        }
        if self.shadows != 0.0 || self.highlights != 0.0 {
            comment.push_str(&format!("\nGyroGrade video tone v1: shadows {:+.2}%, highlights {:+.2}%", self.shadows * 100.0, self.highlights * 100.0));
        }
        if self.exposure != 0.0 || self.saturation != 0.0 || self.warmth != 0.0 || self.tint != 0.0 {
            comment.push_str(&format!("\nGyroGrade basic grade v1: display exposure {:+.2} stops, saturation {:+.2}%, temperature {:+.2}%, tint {:+.2}%", self.exposure, self.saturation*100.0, self.warmth*100.0, self.tint*100.0));
        }
        metadata.set("comment", comment.trim());
        metadata
    }
    pub fn update_from_json(&mut self, obj: &serde_json::Value) {
        if let serde_json::Value::Object(obj) = obj {
            if let Some(v) = obj.get("codec")          .and_then(|x| x.as_str())  { self.codec = v.to_string(); }
            if let Some(v) = obj.get("codec_options")  .and_then(|x| x.as_str())  { self.codec_options = v.to_string(); }
            if let Some(v) = obj.get("output_width")   .and_then(|x| x.as_u64())  { self.output_width = v as usize; }
            if let Some(v) = obj.get("output_height")  .and_then(|x| x.as_u64())  { self.output_height = v as usize; }
            if let Some(v) = obj.get("bitrate")        .and_then(|x| x.as_f64())  { self.bitrate = v; }
            if let Some(v) = obj.get("use_gpu")        .and_then(|x| x.as_bool()) { self.use_gpu = v; }
            if let Some(v) = obj.get("audio")          .and_then(|x| x.as_bool()) { self.audio = v; }
            if let Some(v) = obj.get("pixel_format")   .and_then(|x| x.as_str())  { self.pixel_format = v.to_string(); }

            if let Some(v) = obj.get("lut_url").and_then(|x| x.as_str()) { self.lut_url = v.to_string(); }
            if let Some(v) = obj.get("gamma").and_then(|x| x.as_f64()) { self.gamma = LumaGamma(v); }
            if let Some(v) = obj.get("brightness").and_then(|x| x.as_f64()) { self.brightness = v; }
            if let Some(v) = obj.get("contrast").and_then(|x| x.as_f64()) { self.contrast = v; }
            if let Some(v) = obj.get("shadows").and_then(|x| x.as_f64()) { self.shadows = v; }
            if let Some(v) = obj.get("highlights").and_then(|x| x.as_f64()) { self.highlights = v; }

            if let Some(v) = obj.get("exposure").and_then(|x| x.as_f64()) { self.exposure = v; }
            if let Some(v) = obj.get("saturation").and_then(|x| x.as_f64()) { self.saturation = v; }
            if let Some(v) = obj.get("warmth").and_then(|x| x.as_f64()) { self.warmth = v; }
            if let Some(v) = obj.get("tint").and_then(|x| x.as_f64()) { self.tint = v; }

            // Advanced
            if let Some(v) = obj.get("encoder_options")        .and_then(|x| x.as_str())  { self.encoder_options = v.to_string(); }
            if let Some(v) = obj.get("keyframe_distance")      .and_then(|x| x.as_f64())  { self.keyframe_distance = v; }
            if let Some(v) = obj.get("preserve_other_tracks")  .and_then(|x| x.as_bool()) { self.preserve_other_tracks = v; }
            if let Some(v) = obj.get("pad_with_black")         .and_then(|x| x.as_bool()) { self.pad_with_black = v; }
            if let Some(v) = obj.get("export_trims_separately").and_then(|x| x.as_bool()) { self.export_trims_separately = v; }
            if let Some(v) = obj.get("audio_codec")            .and_then(|x| x.as_str())  { self.audio_codec = v.to_string(); }
            if let Some(v) = obj.get("interpolation")          .and_then(|x| x.as_str())  { self.interpolation = v.to_string(); }

            if let Some(v) = obj.get("metadata").and_then(|x| x.as_object())  {
                if let Some(s) = v.get("comment").and_then(|x| x.as_str()) { self.metadata.comment = s.to_string(); }
            }

            // Backwards compatibility
            if let Some(v) = obj.get("output_path").and_then(|x| x.as_str()) {
                let url = filesystem::path_to_url(v);
                let folder = filesystem::get_folder(&url);
                if !folder.is_empty() {
                    self.output_folder = folder;
                }
                let filename = filesystem::get_filename(&url);
                if !filename.is_empty() {
                    self.output_filename = filename;
                }
            }
            if let Some(v) = obj.get("output_folder").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                // If output_folder is a relative path, resolve it to an absolute path
                if !v.starts_with('/') && !v.contains(":/") && !v.contains(":\\") {
                    ::log::info!("Resolving relative url: {v}. Current url: {}", self.input_url);
                    let current_folder = filesystem::get_folder(&self.input_url);
                    let current_path = filesystem::url_to_path(&current_folder);
                    let mut new_folder = current_path.clone();
                    if !new_folder.ends_with('/') {
                        new_folder.push('/');
                    }
                    new_folder.push_str(v);
                    if !new_folder.ends_with('/') {
                        new_folder.push('/');
                    }
                    self.output_folder = filesystem::path_to_url(&new_folder);
                    ::log::info!("= {}", self.output_folder);
                } else {
                    // Keep a file URL until the muxer opens it so a literal
                    // percent or sequence placeholder is decoded exactly once.
                    self.output_folder = filesystem::path_to_url(v);
                }
            }
            if let Some(v) = obj.get("output_filename").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                self.output_filename = v.to_string();
            }
        }
    }
}

#[derive(Default, QObject)]
pub struct RenderQueue {
    base: qt_base_class!(trait QObject),

    pub queue: qt_property!(RefCell<SimpleListModel<RenderQueueItem>>; NOTIFY queue_changed),
    jobs: HashMap<u32, Job>,

    add: qt_method!(fn(&mut self, additional_data: String, thumbnail_url: QString, overwrite: bool) -> u32),
    remove: qt_method!(fn(&mut self, job_id: u32)),
    clear: qt_method!(fn(&mut self)),

    start: qt_method!(fn(&mut self)),
    pause: qt_method!(fn(&mut self)),
    stop: qt_method!(fn(&mut self)),

    render_job: qt_method!(fn(&mut self, job_id: u32)),
    cancel_job: qt_method!(fn(&self, job_id: u32)),
    reset_job: qt_method!(fn(&mut self, job_id: u32)),
    approve_overwrite: qt_method!(fn(&mut self, job_id: u32)),
    get_gyroflow_data: qt_method!(fn(&self, job_id: u32) -> QString),

    add_file: qt_method!(fn(&mut self, url: String, gyro_url: String, additional_data: String) -> u32),

    get_job_output_filename: qt_method!(fn(&self, job_id: u32) -> QString),
    get_job_output_folder: qt_method!(fn(&self, job_id: u32) -> QUrl),
    set_job_output_filename: qt_method!(fn(&mut self, job_id: u32, new_filename: QString, start: bool)),

    set_pixel_format: qt_method!(fn(&mut self, job_id: u32, format: String)),
    set_error_string: qt_method!(fn(&mut self, job_id: u32, err: QString)),
    set_processing_resolution: qt_method!(fn(&mut self, target_height: i32)),

    file_exists_in_folder: qt_method!(fn(&self, folder: QUrl, filename: QString, separate_trims: bool, job_id: u32) -> bool),
    move_item: qt_method!(fn(&mut self, job_id: u32, step: i32)),

    save_render_queue: qt_method!(fn(&self)),
    restore_render_queue: qt_method!(fn(&mut self, additional_data: String) -> bool),

    main_job_id: qt_property!(u32),
    editing_job_id: qt_property!(u32; NOTIFY queue_changed),

    pub start_timestamp: qt_property!(u64; NOTIFY progress_changed),
    pub end_timestamp: qt_property!(u64; NOTIFY progress_changed),
    current_frame: qt_property!(u64; READ get_current_frame NOTIFY progress_changed),
    total_frames: qt_property!(u64; READ get_total_frames NOTIFY queue_changed),
    pub status: qt_property!(QString; NOTIFY status_changed),

    pub progress_changed: qt_signal!(),
    pub queue_changed: qt_signal!(),
    pub status_changed: qt_signal!(),

    pub render_progress: qt_signal!(job_id: u32, progress: f64, current_frame: usize, total_frames: usize, finished: bool, start_time: f64, is_conversion: bool),
    pub encoder_initialized: qt_signal!(job_id: u32, encoder_name: String),

    pub convert_format: qt_signal!(job_id: u32, format: QString, supported: QString, candidate: QString),
    pub error: qt_signal!(job_id: u32, text: QString, arg: QString, callback: QString),
    pub added: qt_signal!(job_id: u32),
    pub processing_done: qt_signal!(job_id: u32, by_preset: bool),
    pub processing_progress: qt_signal!(job_id: u32, progress: f64),

    get_prev_item_id: qt_method!(fn(&self, job_id: u32) -> u32),
    get_next_item_id: qt_method!(fn(&self, job_id: u32) -> u32),
    get_encoder_options: qt_method!(fn(&self, encoder: String) -> String),
    get_default_encoder: qt_method!(fn(&self, codec: String, gpu: bool) -> String),
    get_active_render_count: qt_method!(fn(&self) -> usize),

    apply_to_all: qt_method!(fn(&mut self, data: String, additional_data: String, to_job_id: u32)),

    pause_flag: Arc<AtomicBool>,

    pub default_suffix: qt_property!(QString),

    when_done: qt_property!(i32; WRITE set_when_done),

    parallel_renders: qt_property!(i32; WRITE set_parallel_renders),
    pub export_project: qt_property!(u32),
    pub(crate) raw_stdout: bool,
    pub export_metadata: Option<(usize, String, serde_json::Value)>,
    pub export_stmap: Option<(usize, String)>,
    pub cli_gamma: Option<LumaGamma>,
    pub overwrite_mode: qt_property!(u32),

    pub request_close: qt_signal!(),

    pub queue_finished: qt_signal!(),

    pub jobs_added: HashSet<u32>,

    paused_timestamp: Option<u64>,
    start_frame: u64,

    stabilizer: Arc<StabilizationManager>,

    processing_resolution: i32,
}

macro_rules! update_model {
    ($this:ident, $job_id:ident, $itm:ident $action:block) => {
        {
            if let Ok(mut q) = $this.queue.try_borrow_mut() {
                if let Some(job) = $this.jobs.get(&$job_id) {
                    if job.queue_index < q.row_count() as usize {
                        //let mut $itm = &mut q[job.queue_index];
                        let mut $itm = q[job.queue_index].clone();
                        $action
                        q.change_line(job.queue_index, $itm);
                        //q.data_changed(job.queue_index);
                    }
                }
            }
        }
    };
}

impl RenderQueue {
    pub fn new(stabilizer: Arc<StabilizationManager>) -> Self {
        Self {
            status: QString::from("stopped"),
            default_suffix: QString::from("_stabilized"),
            processing_resolution: 720,
            stabilizer,
            ..Default::default()
        }
    }

    pub fn set_processing_resolution(&mut self, target_height: i32) {
        self.processing_resolution = target_height;
    }
    pub fn get_stab_for_job(&self, job_id: u32) -> Option<Arc<StabilizationManager>> {
        Some(self.jobs.get(&job_id)?.stab.clone())
    }

    pub fn get_total_frames(&self) -> u64 {
        self.queue.try_borrow().map(|x| x.iter().map(|v| v.total_frames).sum::<u64>().saturating_sub(self.start_frame)).unwrap_or_default()
    }
    pub fn get_current_frame(&self) -> u64 {
        self.queue.try_borrow().map(|x| x.iter().map(|v| v.current_frame).sum::<u64>().saturating_sub(self.start_frame)).unwrap_or_default()
    }

    pub fn set_pixel_format(&mut self, job_id: u32, format: String) {
        if let Some(job) = self.jobs.get_mut(&job_id) {
            if format == "cpu" {
                job.render_options.use_gpu = false;
            } else {
                job.render_options.pixel_format = format;
            }
        }
        update_model!(self, job_id, itm {
            itm.error_string = QString::default();
            itm.status = JobStatus::Queued;
        });
        if self.status.to_string() != "active" {
            self.start();
        }
    }

    pub fn set_job_output_filename(&mut self, job_id: u32, new_filename: QString, start: bool) {
        if new_filename.is_empty() { return; }
        if let Some(job) = self.jobs.get_mut(&job_id) {
            job.render_options.output_filename = new_filename.to_string();
            job.render_options.overwrite_existing_output = false;
            job.project_data = Self::get_gyroflow_data_internal(&job.stab, &job.additional_data, &job.render_options);
        }
        update_model!(self, job_id, itm {
            itm.output_filename = new_filename;
            itm.display_output_path = QString::from(filesystem::display_folder_filename(&itm.output_folder.to_string(), &itm.output_filename.to_string()));
            itm.error_string = QString::default();
            itm.status = JobStatus::Queued;
        });
        if start && self.status.to_string() != "active" {
            self.start();
        }
    }

    pub fn move_item(&mut self, job_id: u32, step: i32) {
        if let Some(job) = self.jobs.get_mut(&job_id) {
            if let Ok(mut q) = self.queue.try_borrow_mut() {
                let old_index = job.queue_index;
                let new_index = ((old_index as i32) + step).max(0).min(q.row_count() - 1) as usize;
                let itm = q[old_index].clone();
                q.remove(old_index);
                q.insert(new_index, itm);

                // Update all indices
                for (i, v) in q.iter().enumerate() {
                    if let Some(job) = self.jobs.get_mut(&v.job_id) {
                        job.queue_index = i;
                    }
                }
            }
        }
        self.queue_changed();
    }

    pub fn set_error_string(&mut self, job_id: u32, err: QString) {
        update_model!(self, job_id, itm {
            itm.error_string = err;
            itm.status = JobStatus::Error;
        });
    }

    pub fn add(&mut self, additional_data: String, thumbnail_url: QString, overwrite: bool) -> u32 {
        let job_id = if self.editing_job_id > 0 {
            self.editing_job_id
        } else {
            fastrand::u32(1..2147483640)
        };
        if self.editing_job_id > 0 {
            self.editing_job_id = 0;
            self.queue_changed();
        }

        if let Ok(obj) = serde_json::from_str(&additional_data) as serde_json::Result<serde_json::Value> {
            if let Some(out) = obj.get("output") {
                if let Ok(mut render_options) = serde_json::from_value(out.clone()) as serde_json::Result<RenderOptions> {
                    render_options.update_from_json(out);
                    render_options.overwrite_existing_output = overwrite;
                    let stab = self.stabilizer.get_cloned();

                    // If it's added from main UI, never do the additional autosync, nor the optical analysis (it's done there)
                    if let Some(ref mut obj) = stab.lens.write().sync_settings {
                        if let Some(x) = obj.as_object_mut() { x.remove("do_autosync"); x.remove("do_optical_correction"); }
                    }

                    self.add_internal(job_id, Arc::new(stab), render_options, additional_data, thumbnail_url);
                }
            }
        }
        job_id
    }

    pub fn add_internal(&mut self, job_id: u32, stab: Arc<StabilizationManager>, mut render_options: RenderOptions, additional_data: String, thumbnail_url: QString) {
        let size = stab.params.read().size;
        stab.set_render_params(size, (render_options.output_width, render_options.output_height));

        let params = stab.params.read();
        let trim_ratio = params.get_trim_ratio();
        let video_url = stab.input_file.read().url.clone();

        let editing = self.jobs.contains_key(&job_id);

        if editing {
            update_model!(self, job_id, itm {
                itm.output_folder = QString::from(render_options.output_folder.as_str());
                itm.output_filename = QString::from(render_options.output_filename.as_str());
                itm.display_output_path = QString::from(filesystem::display_folder_filename(render_options.output_folder.as_str(), render_options.output_filename.as_str()));
                itm.export_settings = QString::from(render_options.settings_string(params.fps));
                itm.thumbnail_url = thumbnail_url;
                itm.current_frame = 0;
                itm.total_frames = (params.frame_count as f64 * trim_ratio).ceil() as u64;
                itm.start_timestamp = 0;
                itm.start_timestamp2 = 0;
                itm.start_timestamp_frame = 0;
                itm.end_timestamp = 0;
                itm.error_string = QString::default();
                itm.status = JobStatus::Queued;
                itm.frame_times.clear();
            });
        } else {
            let mut q = self.queue.borrow_mut();
            q.push(RenderQueueItem {
                job_id,
                input_file: QString::from(video_url.as_str()),
                input_filename: QString::from(filesystem::get_filename(&video_url)),
                output_folder: QString::from(render_options.output_folder.as_str()),
                output_filename: QString::from(render_options.output_filename.as_str()),
                display_output_path: QString::from(filesystem::display_folder_filename(render_options.output_folder.as_str(), render_options.output_filename.as_str())),
                export_settings: QString::from(render_options.settings_string(params.fps)),
                thumbnail_url,
                current_frame: 0,
                total_frames: (params.frame_count as f64 * trim_ratio).ceil() as u64,
                start_timestamp: 0,
                start_timestamp2: 0,
                start_timestamp_frame: 0,
                end_timestamp: 0,
                processing_progress: 0.0,
                error_string: QString::default(),
                frame_times: Default::default(),
                status: JobStatus::Queued,
            });
        }
        drop(params);

        render_options.input_url = stab.input_file.read().url.clone();
        render_options.input_filename = filesystem::get_filename(&render_options.input_url);
        let project_data = Self::get_gyroflow_data_internal(&stab, &additional_data, &render_options);

        self.jobs.insert(job_id, Job {
            queue_index: 0,
            render_options,
            additional_data,
            cancel_flag: Default::default(),
            project_data,
            stab: stab.clone()
        });
        self.update_queue_indices();

        self.queue_changed();
        self.added(job_id);
    }

    pub fn get_job_output_folder(&self, job_id: u32) -> QUrl {
        let q = self.queue.borrow();
        if let Some(job) = self.jobs.get(&job_id) {
            if job.queue_index < q.row_count() as usize {
                return QUrl::from(q[job.queue_index].output_folder.clone());
            }
        }
        QUrl::default()
    }
    pub fn get_job_output_filename(&self, job_id: u32) -> QString {
        let q = self.queue.borrow();
        if let Some(job) = self.jobs.get(&job_id) {
            if job.queue_index < q.row_count() as usize {
                return q[job.queue_index].output_filename.clone();
            }
        }
        QString::default()
    }
    pub fn remove(&mut self, job_id: u32) {
        if let Some(job) = self.jobs.get(&job_id) {
            job.cancel_flag.store(true, SeqCst);
            self.queue.borrow_mut().remove(job.queue_index);
            if self.editing_job_id == job_id {
                self.editing_job_id = 0;
            }
            self.queue_changed();
        }
        self.jobs.remove(&job_id);
        self.update_queue_indices();

        if self.status.to_string() == "active" {
            self.start_frame = 0;
            self.start_timestamp = Self::current_timestamp();
            self.start_frame = self.get_current_frame();
            self.progress_changed();
        }
    }
    pub fn clear(&mut self) {
        let mut to_delete = Vec::new();
        for v in self.queue.borrow().iter() {
            if v.status != JobStatus::Rendering {
                to_delete.push(v.job_id);
            }
        }
        for job_id in to_delete {
            self.remove(job_id);
        }
    }
    fn update_queue_indices(&mut self) {
        for (i, v) in self.queue.borrow().iter().enumerate() {
            if let Some(job) = self.jobs.get_mut(&v.job_id) {
                job.queue_index = i;
            }
        }
    }
    fn current_timestamp() -> u64 {
        if let Ok(time) = std::time::SystemTime::now().duration_since(std::time::SystemTime::UNIX_EPOCH) {
            time.as_millis() as u64
        } else {
            0
        }
    }

    pub(crate) fn configure_raw_io(
        &mut self,
        job_id: u32,
        raw_stdin: bool,
        raw_stdout: Option<&crate::cli_raw::RawVideoSpec>,
        explicit_output: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let job = self.jobs.get_mut(&job_id).ok_or("Missing raw video job")?;
        let options = &mut job.render_options;
        if raw_stdin && !job.stab.gyro.read().has_motion() {
            return Err("No motion data could be loaded from the external gyro log".into());
        }
        if let Some(spec) = raw_stdout {
            if let Some(settings) = explicit_output {
                options.update_from_json(settings);
            }
            let params = job.stab.params.read();
            let fps = params.get_scaled_fps();
            if (fps - spec.fps()).abs() > 0.00001_f64.max(spec.fps() * 0.00001) ||
                (params.video_speed - 1.0).abs() > f64::EPSILON ||
                job.stab.keyframes.read().is_keyframed_internally(&gyroflow_core::keyframes::KeyframeType::VideoSpeed)
            {
                return Err(format!("Raw stdout requires the video frame rate ({fps:.6} fps) and no speed changes"));
            }
            drop(params);
            options.codec = "Raw YUV".into();
            options.codec_options.clear();
            options.use_gpu = false;
            options.audio = false;
            options.preserve_other_tracks = false;
            options.export_trims_separately = false;
            options.output_width = spec.width;
            options.output_height = spec.height;
            options.pixel_format = spec.pixel_format.into();
            job.stab.set_output_size(spec.width, spec.height);
            let export_settings = QString::from(options.settings_string(fps));
            update_model!(self, job_id, item {
                item.display_output_path = QString::from("stdout");
                item.export_settings = export_settings;
            });
        }
        Ok(())
    }

    pub fn start(&mut self) {
        let paused = self.pause_flag.load(SeqCst);

        self.pause_flag.store(false, SeqCst);

        self.status = QString::from("active");
        self.status_changed();

        if !paused && self.start_timestamp == 0 {
            self.start_frame = 0;
            self.start_timestamp = Self::current_timestamp();
            self.start_frame = self.get_current_frame();
            self.progress_changed();
        } else if let Some(paused_timestamp) = self.paused_timestamp.take() {
            let diff =  Self::current_timestamp() - paused_timestamp;
            self.start_timestamp += diff;
            let mut q = self.queue.borrow_mut();
            for i in 0..q.row_count() as usize {
                //let mut v = &mut q[i];
                let mut v = q[i].clone();
                if v.start_timestamp > 0 && v.current_frame < v.total_frames {
                    v.start_timestamp += diff;
                    v.frame_times.clear();
                    //q.data_changed(i);
                    q.change_line(i, v);
                }
            }
        }

        loop {
            if self.get_active_render_count() >= self.parallel_renders.max(1) as usize {
                break;
            }

            let mut job_id = None;
            for v in self.queue.borrow().iter() {
                if v.current_frame == 0 && v.total_frames > 0 && v.status == JobStatus::Queued && (v.processing_progress == 0.0 || v.processing_progress == 1.0) {
                    job_id = Some(v.job_id);
                    break;
                }
            }
            if let Some(job_id) = job_id {
                self.render_job(job_id);
            } else {
                if self.get_active_render_count() == 0 {
                    let all_finished = {
                        let queue = self.queue.borrow();
                        queue.row_count() > 0 && queue.iter().all(|v| v.status == JobStatus::Finished)
                    };
                    if all_finished && self.start_timestamp > 0 {
                        self.post_render_action();
                    }
                    self.queue_finished();

                    self.start_frame = 0;
                    self.start_timestamp = 0;
                    self.progress_changed();

                    self.status = QString::from("stopped");
                    self.status_changed();
                }
                break;
            }
        }
    }
    pub fn pause(&mut self) {
        self.pause_flag.store(true, SeqCst);
        self.paused_timestamp = Some(Self::current_timestamp());

        self.status = QString::from("paused");
        self.status_changed();
    }
    pub fn stop(&mut self) {
        self.pause_flag.store(false, SeqCst);
        for (_id, job) in self.jobs.iter() {
            job.cancel_flag.store(true, SeqCst);
        }
        self.start_timestamp = 0;
        self.start_frame = 0;
        self.paused_timestamp = None;
        self.status = QString::from("stopped");
        self.status_changed();
    }

    fn post_render_action(&self) {
        // If it was running for at least 1 minute
        if Self::current_timestamp() - self.start_timestamp > 60000 && self.when_done > 0 {
            self.request_close();

            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            {
                fn system_shutdown(reboot: bool) {
                    #[cfg(target_os = "windows")]
                    {
                        let msg = util::tr("App", &format!("Gyroflow will {} the computer in 60 seconds because all tasks have been completed.", if reboot { "reboot" } else { "shut down" }));
                        let _ = if reboot {
                            system_shutdown::reboot_with_message(&msg, 60, false)
                        } else {
                            system_shutdown::shutdown_with_message(&msg, 60, false)
                        };
                    }

                    #[cfg(not(target_os = "windows"))]
                    let _ = if reboot { system_shutdown::reboot() } else { system_shutdown::shutdown() };
                }

                match self.when_done {
                    1 => { system_shutdown(false); }
                    2 => { system_shutdown(true); }
                    3 => { let _ = system_shutdown::sleep(); }
                    4 => { let _ = system_shutdown::hibernate(); }
                    5 => { let _ = system_shutdown::logout(); }
                    _ => { }
                }
            }
        }
    }

    pub fn set_when_done(&mut self, v: i32) {
        self.when_done = v;
        #[cfg(target_os = "macos")]
        if v > 0 && v != 6 {
            let _ = system_shutdown::request_permission_dialog();
        }
    }
    pub fn get_active_render_count(&self) -> usize {
        self.queue.borrow().iter().filter(|v| v.total_frames > 0 && v.status == JobStatus::Rendering).count()
    }
    pub fn get_pending_count(&self) -> usize {
        self.queue.borrow().iter().filter(|v| v.total_frames > 0 && v.status == JobStatus::Queued).count()
    }
    pub fn set_parallel_renders(&mut self, v: i32) {
        self.parallel_renders = v;

        if self.status.to_string() == "active" {
            self.start();
        }
    }

    pub fn cancel_job(&self, job_id: u32) {
        if let Some(job) = self.jobs.get(&job_id) {
            job.cancel_flag.store(true, SeqCst);
        }
    }
    pub fn approve_overwrite(&mut self, job_id: u32) {
        if let Some(job) = self.jobs.get_mut(&job_id) {
            job.render_options.overwrite_existing_output = true;
        }
        self.reset_job(job_id);
    }

    pub fn reset_job(&mut self, job_id: u32) {
        if let Some(job) = self.jobs.get_mut(&job_id) {
            job.cancel_flag.store(true, SeqCst);
            job.cancel_flag = Arc::new(AtomicBool::new(false));
        }
        update_model!(self, job_id, itm {
            itm.error_string = QString::default();
            itm.current_frame = 0;
            itm.status = JobStatus::Queued;
        });
    }
    fn finish_render_attempt(&mut self) {
        if self.get_active_render_count() == 0 {
            core::clear_gpu_cache_on_all_workers();
        }
        if self.status == "active".into() {
            self.start();
        }
    }

    pub fn save_render_queue(&self) {
        let mut all = Vec::new();
        for v in self.queue.borrow().iter() {
            if v.total_frames > 0 && v.status != JobStatus::Finished {
                if let Ok(data) = serde_json::from_str(&self.get_gyroflow_data(v.job_id).to_string()) as serde_json::Result<serde_json::Value> {
                    all.push(data);
                }
            }
        }
        gyroflow_core::settings::set("renderQueue", serde_json::to_value(&all).unwrap_or_default());
    }

    pub fn restore_render_queue(&mut self, additional_data: String) -> bool {
        let rq = gyroflow_core::settings::get("renderQueue", Default::default());
        let rqv = match rq {
            serde_json::Value::String(v) => serde_json::from_str(&v) as serde_json::Result<Vec<serde_json::Value>>,
            serde_json::Value::Array(v) => Ok(v),
            _ => return false
        };
        if let Ok(val) = rqv {
            for x in &val {
                if let Some(project) = x.get("project_file").and_then(|x| x.as_str()) {
                    #[allow(unused_mut)]
                    let mut project = project.to_string();
                    #[cfg(any(target_os = "macos", target_os = "ios"))]
                    if let Some(bookmark) = x.get("project_file_bookmark").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                        let (resolved, _is_stale) = filesystem::apple::resolve_bookmark(bookmark, None);
                        if !resolved.is_empty() { project = resolved; }
                    }
                    self.add_file_with_color(project, String::new(), additional_data.clone(), x.get("queued_color").cloned());
                } else if let Ok(data) = serde_json::to_string(&x) {
                    self.add_file(data, String::new(), additional_data.clone());
                }
            }
            return !val.is_empty();
        }
        false
    }

    fn get_gyroflow_data_internal(stab: &StabilizationManager, additional_data: &str, render_options: &RenderOptions) -> Option<String> {
        let project_file = stab.input_file.read().project_file_url.clone();
        let additional_data = queued_project::snapshot_settings(
            additional_data,
            serde_json::to_value(render_options).ok()?,
            project_file.as_deref(),
            create_queue_bookmark,
        );
        // The queue owns the configuration and parsed motion data. Passing no
        // destination URL produces app-scoped bookmarks for this in-memory file.
        stab.export_gyroflow_data(core::GyroflowProjectType::WithGyroData, &additional_data, None).ok()
    }

    pub fn get_gyroflow_data(&self, job_id: u32) -> QString {
        if let Some(job) = self.jobs.get(&job_id) {
            job.project_data.clone().map(QString::from).unwrap_or_default()
        } else {
            QString::default()
        }
    }

    pub fn render_job(&mut self, job_id: u32) {
        // CLI presets can change destinations and trims. Verify the final settings
        // here, even for jobs that passed the earlier GUI check.
        let conflict = self.jobs.get(&job_id).and_then(|job| {
            let queue = self.queue.borrow();
            if !self.checks_video_output() || job.queue_index >= queue.row_count() as usize
                || matches!(queue[job.queue_index].status, JobStatus::Rendering | JobStatus::Finished) {
                return None;
            }
            let names = Self::output_names(job);
            if self.overlaps_source(&job.render_options.output_folder, &names) {
                return Some(QString::from("The export would replace an input file. Choose a different output filename or folder."));
            }
            (!job.render_options.overwrite_existing_output && Self::output_exists_on_disk(&job.render_options.output_folder, &names))
                .then(|| Self::output_exists_message(job))
        });
        if let Some(msg) = conflict {
            update_model!(self, job_id, itm {
                itm.error_string = msg.clone();
                itm.status = JobStatus::Error;
            });
            self.error(job_id, msg, QString::default(), QString::default());
            return;
        }

        if let Some(job) = self.jobs.get(&job_id) {
            {
                let mut q = self.queue.borrow_mut();
                if job.queue_index < q.row_count() as usize {
                    //let mut itm = &mut q[job.queue_index];
                    let mut itm = q[job.queue_index].clone();
                    if itm.status == JobStatus::Rendering || itm.status == JobStatus::Finished {
                        ::log::warn!("Job is already rendering {}", job_id);
                        return;
                    }
                    itm.status = JobStatus::Rendering;
                    //q.data_changed(job.queue_index);
                    q.change_line(job.queue_index, itm);
                }
            }
            job.cancel_flag.store(false, SeqCst);
            let generation = Arc::downgrade(&job.cancel_flag);
            let current_job = move |queue: &Self| {
                queue.jobs.get(&job_id).is_some_and(|job| generation.ptr_eq(&Arc::downgrade(&job.cancel_flag)))
            };

            let stab = job.stab.clone();

            rendering::clear_log();

            let rendered_frames = Arc::new(AtomicUsize::new(0));
            let rendered_frames2 = rendered_frames.clone();
            let is_current = current_job.clone();
            let progress = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (progress, current_frame, total_frames, finished, is_conversion): (f64, usize, usize, bool, bool)| {
                if !is_current(this) { return; }
                rendered_frames2.store(current_frame, SeqCst);

                let mut start_time = 0;

                update_model!(this, job_id, itm {
                    itm.current_frame = current_frame as u64;
                    itm.total_frames = total_frames as u64;
                    if itm.start_timestamp == 0 {
                        itm.start_timestamp = Self::current_timestamp();
                    }
                    start_time = itm.start_timestamp;
                    itm.end_timestamp = Self::current_timestamp();
                    itm.frame_times.push_back((itm.current_frame, itm.end_timestamp));
                    if itm.end_timestamp - itm.start_timestamp > 10000 { // 10s average
                        if let Some(el) = itm.frame_times.pop_front() {
                            itm.start_timestamp_frame = el.0;
                            itm.start_timestamp2 = el.1;
                        }
                    }
                    if finished {
                        itm.status = JobStatus::Finished;
                    }
                });

                this.end_timestamp = Self::current_timestamp();
                this.render_progress(job_id, progress, current_frame, total_frames, finished, start_time as f64, is_conversion);
                this.progress_changed();

                if finished {
                    this.finish_render_attempt();
                }
            });
            let is_current = current_job.clone();
            let processing = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, progress: f64| {
                if !is_current(this) { return; }
                update_model!(this, job_id, itm {
                    itm.processing_progress = progress;
                });
                this.processing_progress(job_id, progress);
            });
            let is_current = current_job.clone();
            let encoder_initialized = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, encoder_name: String| {
                if !is_current(this) { return; }
                if let Some(job) = this.jobs.get(&job_id) {
                    if job.render_options.use_gpu && (encoder_name == "libx264" || encoder_name == "libx265" || encoder_name == "prores_ks") {
                        update_model!(this, job_id, itm {
                            itm.error_string = QString::from("uses_cpu");
                        });
                    }
                }
                this.encoder_initialized(job_id, encoder_name);
            });

            let is_current = current_job.clone();
            let err = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (msg, mut arg): (String, String)| {
                if !is_current(this) { return; }
                arg.push_str("\n\n");
                arg.push_str(&rendering::get_log());

                update_model!(this, job_id, itm {
                    itm.error_string = QString::from(arg.clone());
                    itm.status = JobStatus::Error;
                });

                this.error(job_id, QString::from(msg), QString::from(arg), QString::default());
                this.render_progress(job_id, 1.0, 0, 0, true, 0.0, false);

                this.finish_render_attempt();
            });

            let is_current = current_job.clone();
            let convert_format = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (format, mut supported, candidate): (String, String, String)| {
                if !is_current(this) { return; }
                use itertools::Itertools;
                supported = supported
                    .split(',')
                    .filter(|v| !["CUDA", "D3D11", "D3D12","BGRZ", "RGBZ", "BGRA", "UYVY422", "VIDEOTOOLBOX", "DXVA2", "MEDIACODEC", "VULKAN", "OPENCL", "QSV"].contains(v))
                    .join(",");

                update_model!(this, job_id, itm {
                    itm.error_string = QString::from(format!("convert_format:{format};{supported};{candidate}"));
                    itm.status = JobStatus::Error;
                });

                this.convert_format(job_id, QString::from(format), QString::from(supported), QString::from(candidate));
                this.render_progress(job_id, 1.0, 0, 0, true, 0.0, false);

                this.finish_render_attempt();
            });
            let params = stab.params.read();
            let trim_ratio = params.get_trim_ratio();
            let total_frame_count = params.frame_count;
            drop(params);
            let mut input_file = stab.input_file.read().clone();
            let filename = filesystem::get_filename(&input_file.url);
            let mut render_options = job.render_options.clone();
            let raw_stdout = self.raw_stdout;
            if let Some(gamma) = self.cli_gamma {
                render_options.gamma = gamma;
            }

            progress((0.0, 0, (total_frame_count as f64 * trim_ratio).round() as usize, false, false));

            let cancel_flag = job.cancel_flag.clone();
            let pause_flag = self.pause_flag.clone();
            let export_project  = self.export_project;
            let export_metadata = self.export_metadata.clone();
            let export_stmap    = self.export_stmap.clone();
            let default_suffix = self.default_suffix.to_string();
            let mut additional_data = job.additional_data.clone();
            let mut proc_height = self.processing_resolution;
            if let Some(ref ss) = stab.lens.read().sync_settings {
                if let Some(pr) = ss.get("processing_resolution").and_then(|x| x.as_u64()) {
                    proc_height = pr as i32;
                }
            }

            let processing2 = processing.clone();
            core::run_threaded(move || {
                // Before the sync: motion data set aside has nothing to sync
                let optical = Self::optical_correction_requested(&stab);
                if let Err(message) = Self::do_autosync(stab.clone(), processing, &input_file, cancel_flag.clone(), proc_height) {
                    return err(("An error occurred: %1".into(), message));
                }
                if cancel_flag.load(SeqCst) {
                    return err(("Rendering cancelled%1".into(), String::new()));
                }
                if optical {
                    if let Err(e) = Self::do_optical_correction(&stab, processing2, cancel_flag.clone(), pause_flag.clone()) {
                        return if cancel_flag.load(SeqCst) {
                            err(("Optical analysis cancelled%1".to_string(), String::new()))
                        } else {
                            err(("An error occured: %1".to_string(), e))
                        };
                    }
                }
                stab.recompute_blocking();

                if let Some((opt, path, fields)) = export_metadata {
                    let result = || -> Result<(), core::GyroflowCoreError> {
                        let url = filesystem::path_to_url(&path);
                        match opt {
                            1 => {
                                let gyro_url = stab.input_file.read().url.clone();
                                let contents = gyroflow_core::gyro_export::export_full_metadata(&gyro_url, &stab)?;
                                filesystem::write(&url, contents.as_bytes())?;
                            },
                            2 => {
                                if let Ok(contents) = serde_json::to_string_pretty(&stab.gyro.read().file_metadata) {
                                    filesystem::write(&url, contents.as_bytes())?;
                                }
                            },
                            3 => {
                                let filename = filesystem::get_filename(&url).to_ascii_lowercase();
                                let contents = gyroflow_core::gyro_export::export_gyro_data(&filename, &serde_json::to_string(&fields).unwrap(), &stab);
                                filesystem::write(&url, contents.as_bytes())?
                            }
                            _ => { }
                        }
                        Ok(())
                    };
                    if let Err(e) = result() {
                        err(("An error occurred: %1".to_string(), e.to_string()));
                    } else {
                        progress((1.0, 1, 1, true, false));
                    }
                    return;
                }
                if let Some((opt, path)) = export_stmap {
                    let per_frame = opt == 2;
                    let folder_url = filesystem::path_to_url(&path);
                    let total = if per_frame { stab.params.read().frame_count } else { 1 };
                    let mut processed = 0;
                    progress((0.0, processed, total, false, false));
                    for (fname_base, frame, dist, undist) in core::stmap::generate_stmaps(&stab, per_frame) {
                        if let Err(e) = filesystem::write(&filesystem::get_file_url(&folder_url, &format!("{fname_base}-undistort-{frame}.exr"), true), &undist) {
                            return err((e.to_string(), String::new()));
                        }
                        if let Err(e) = filesystem::write(&filesystem::get_file_url(&folder_url, &format!("{fname_base}-redistort-{frame}.exr"), true), &dist) {
                            return err((e.to_string(), String::new()));
                        }
                        processed += 1;
                        progress((processed as f64 / total as f64, processed, total, false, false));

                        if cancel_flag.load(SeqCst) { break; }
                    }
                    progress((1.0, total, total, true, false));
                    return;
                }

                if export_project > 0 {
                    if let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_str(&additional_data) as serde_json::Result<serde_json::Value> {
                        if let Ok(output) = serde_json::to_value(&render_options) {
                            obj.insert("output".into(), output);
                        }
                        additional_data = serde_json::to_string(&obj).unwrap_or_default();
                    }
                    let gf_folder = render_options.output_folder.to_owned();
                    let gf_file = filesystem::filename_with_extension(&render_options.output_filename.replace(&default_suffix, ""), "gyroflow");
                    let gf_url = filesystem::get_file_url(&gf_folder, &gf_file, true);
                    let result = match export_project {
                        1 => stab.export_gyroflow_file(&gf_url, core::GyroflowProjectType::Simple, &additional_data),
                        2 => stab.export_gyroflow_file(&gf_url, core::GyroflowProjectType::WithGyroData, &additional_data),
                        3 => stab.export_gyroflow_file(&gf_url, core::GyroflowProjectType::WithProcessedData, &additional_data),
                        4 => stab.export_gyroflow_file(&gf_url, core::GyroflowProjectType::WithGyroData, &additional_data),
                        _ => { Err(gyroflow_core::GyroflowCoreError::Unknown) }
                    };
                    if let Err(e) = result {
                        return err((e.to_string(), String::new()));
                    }
                    if export_project != 4 {
                        return progress((1.0, 1, 1, true, false));
                    }
                }

                // Assumes regular filesystem
                if filename.to_ascii_lowercase().ends_with(".r3d") || filename.to_ascii_lowercase().ends_with(".nev") {
                    let mov_url = filesystem::get_file_url(&filesystem::get_folder(&input_file.url), &filesystem::filename_with_extension(&filesystem::get_filename(&input_file.url), "mov"), false);
                    if filesystem::exists(&mov_url) {
                        input_file.url = mov_url.clone();
                    } else {
                        let in_file = input_file.url.clone();

                        let mut frame = 0;
                        let mut conversion_error = None;
                        let r3d_progress = |(percent, error_str, out_url): (f64, String, String)| {
                            if !error_str.is_empty() {
                                conversion_error = Some(error_str);
                            } else {
                                progress((percent * 0.98, frame, total_frame_count + 1, false, true));
                                input_file.url = out_url;
                                frame += 1;
                            }
                        };
                        let format = gyroflow_core::settings::get_u64("r3dConvertFormat", 0) as i32;
                        let force_primary = gyroflow_core::settings::get_u64("r3dColorMode", 0) as i32;

                        let gamma_curves = [-1, 1, 2, 3, 4, 5, 6, 14, 15, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37];
                        let color_spaces = [2, 0, 1, 14, 15, 5, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27];
                        let gamma = gamma_curves.get(gyroflow_core::settings::get_u64("r3dGammaCurve", 7) as usize).copied().unwrap_or(gamma_curves[7]);
                        let space = color_spaces[gyroflow_core::settings::get_u64("r3dColorSpace", 0) as usize];
                        let additional_params = gyroflow_core::settings::get_str("r3dRedlineParams", "");
                        crate::external_sdk::r3d::REDSdk::convert_r3d(&in_file, format, force_primary > 0, gamma, space, &additional_params, r3d_progress, cancel_flag.clone());
                        if let Some(message) = conversion_error {
                            return err(("An error occurred: %1".into(), message));
                        }
                        if cancel_flag.load(SeqCst) {
                            std::thread::sleep(std::time::Duration::from_secs(2));
                            let _ = filesystem::remove_file(&mov_url);
                            err(("Conversion cancelled%1".to_string(), "".to_string()));
                            return;
                        }
                    }
                }

                let num_ranges = stab.params.read().trim_ranges.len();
                let ranges_to_render = if render_options.export_trims_separately && num_ranges > 0 {
                    (0..num_ranges).map(Some).collect::<Vec<_>>()
                } else {
                    vec![None]
                };
                let original_gpu_decode = stab.gpu_decoding.load(SeqCst);
                'ranges: for range in ranges_to_render {
                    if cancel_flag.load(SeqCst) {
                        err(("Rendering cancelled%1".into(), String::new()));
                        break;
                    }
                    let mut i = 0;
                    loop {
                        let result = rendering::render(stab.clone(), progress.clone(), &input_file, &render_options, i, range, cancel_flag.clone(), pause_flag.clone(), encoder_initialized.clone(), raw_stdout);
                        if let Err(e) = result {
                            if matches!(e, rendering::FFmpegError::Cancelled | rendering::FFmpegError::CannotOpenOutputFile(_)) {
                                err(("An error occurred: %1".into(), e.to_string()));
                                break 'ranges;
                            }
                            // A pipe cannot roll back bytes that were already read.
                            if raw_stdout {
                                err(("Raw stdout failed: %1".to_string(), e.to_string()));
                                break 'ranges;
                            }
                            if matches!(e, rendering::FFmpegError::ExportLut(_) | rendering::FFmpegError::VideoFilter(_)) {
                                // Color and filter errors cannot be fixed by trying another decoder.
                                err(("An error occurred: %1".to_string(), e.to_string()));
                                break 'ranges;
                            }
                            if let rendering::FFmpegError::PixelFormatNotSupported((fmt, supported, candidate)) = e {
                                let candidate = if let Some(c) = candidate { format!("{c:?}").to_ascii_lowercase().to_string() } else { String::new() };
                                convert_format((format!("{fmt:?}"), supported.into_iter().map(|v| format!("{:?}", v)).collect::<Vec<String>>().join(","), candidate));
                                break 'ranges;
                            }
                            if original_gpu_decode && stab.gpu_decoding.load(SeqCst) && matches!(e, rendering::FFmpegError::GPUDecodingFailed) {
                                stab.gpu_decoding.store(false, SeqCst);
                                continue;
                            }
                            if rendered_frames.load(SeqCst) == 0 {
                                if (0..4).contains(&i) {
                                    // Try 4 times with different GPU decoders
                                    i += 1;
                                    continue;
                                }
                                if (0..5).contains(&i) {
                                    // Try without GPU decoder
                                    i = -1;
                                    continue;
                                }
                            }
                            err(("An error occurred: %1".to_string(), e.to_string()));
                            break 'ranges;
                        } else {
                            // Render ok
                            break;
                        }
                    }
                }
                stab.gpu_decoding.store(original_gpu_decode, SeqCst);
            });
        }
    }

    fn get_output_folder(input_url: &str, ui_output_folder: &str) -> String {
        if !ui_output_folder.is_empty() {
            return ui_output_folder.to_owned();
        }
        filesystem::get_folder(input_url)
    }
    fn get_output_filename(input_url: &str, suffix: &str, render_options: &RenderOptions, override_ext: Option<&str>) -> String {
        if !render_options.output_filename.is_empty() {
            return render_options.output_filename.to_owned();
        }
        let mut filename = filesystem::get_filename(input_url);

        let mut ext = override_ext.unwrap_or(match render_options.codec.as_ref() {
            "ProRes"        => ".mov",
            "DNxHD"         => ".mov",
            "CineForm"      => ".mov",
            "EXR Sequence"  => "_%05d.exr",
            "PNG Sequence"  => "_%05d.png",
            _ => ".mp4"
        });
        if ext == ".mp4" && render_options.preserve_other_tracks {
            ext = ".mov";
        }
        if let Some(pos) = filename.rfind('.') {
            filename = filename[..pos].to_owned();
        }

        format!("{filename}{suffix}{ext}")
    }

    pub fn add_file(&mut self, url: String, gyro_url: String, additional_data: String) -> u32 {
        self.add_file_with_color(url, gyro_url, additional_data, None)
    }

    fn add_file_with_color(&mut self, url: String, gyro_url: String, additional_data: String, job_color: Option<serde_json::Value>) -> u32 {
        let job_id = fastrand::u32(1..2147483640);

        let is_gf_data = url.starts_with('{');

        let err = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (msg, arg): (String, String)| {
            ::log::warn!("[add_file]: {}", arg);
            update_model!(this, job_id, itm {
                itm.error_string = QString::from(arg.clone());
                itm.status = JobStatus::Error;
            });
            this.error(job_id, QString::from(msg), QString::from(arg), QString::default());
        });
        let check_gui_output = self.checks_video_output() && !crate::cli::will_run_in_console();
        let processing_done = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, _: ()| {
            if let Some(job) = this.jobs.get(&job_id) {
                if check_gui_output && Self::job_output_exists_on_disk(job) {
                    let msg = Self::output_exists_message(job);
                    update_model!(this, job_id, itm {
                        itm.error_string = msg.clone();
                        itm.status = JobStatus::Error;
                    });
                    this.error(job_id, msg, QString::default(), QString::default());
                }
            }

            this.processing_done(job_id, false);
        });
        // Failures must report the end of the processing phase too, otherwise the job would stay in
        // `jobs_added` forever and the CLI would never start the render queue (and never exit).
        let processing_failed = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, _: ()| {
            this.processing_done(job_id, false);
        });

        let suffix = self.default_suffix.to_string();

        let stabilizer = self.stabilizer.clone();

        let additional_data2 = additional_data.clone();
        let additional_data3 = additional_data.clone();
        let mut processing_started = false;
        if let Ok(additional_data) = serde_json::from_str(&additional_data) as serde_json::Result<serde_json::Value> {
            let mut sync_options = serde_json::Value::default();
            if let Some(sync) = additional_data.get("synchronization") {
                sync_options = sync.clone();
            }
            if let Some(out) = additional_data.get("output") {
                let has_output_width  = out.as_object().map(|x| x.contains_key("output_width")).unwrap_or_default() && out.get("output_width").and_then(|x| x.as_i64()).unwrap_or_default() > 0;
                let has_output_height = out.as_object().map(|x| x.contains_key("output_height")).unwrap_or_default() && out.get("output_height").and_then(|x| x.as_i64()).unwrap_or_default() > 0;

                let override_ext = out.get("output_extension").and_then(|x| x.as_str()).map(|x| x.to_owned());
                if let Ok(mut render_options) = serde_json::from_value(out.clone()) as serde_json::Result<RenderOptions> {
                    render_options.update_from_json(out);
                    let smoothing = stabilizer.smoothing.read().clone();
                    let params = stabilizer.params.read();

                    let stab = StabilizationManager {
                        params: Arc::new(RwLock::new(core::stabilization_params::StabilizationParams {
                            fov:                    params.fov,
                            background:             params.background,
                            adaptive_zoom_window:   params.adaptive_zoom_window,
                            lens_correction_amount: params.lens_correction_amount,
                            light_refraction_coefficient: params.light_refraction_coefficient,
                            background_mode:           params.background_mode,
                            background_margin:         params.background_margin,
                            background_margin_feather: params.background_margin_feather,
                            current_device:            params.current_device,
                            video_speed:               params.video_speed,
                            video_speed_affects_smoothing: params.video_speed_affects_smoothing,
                            video_speed_affects_zooming:   params.video_speed_affects_zooming,
                            video_speed_affects_zooming_limit: params.video_speed_affects_zooming_limit,
                            of_method:                 params.of_method,
                            adaptive_zoom_method:      params.adaptive_zoom_method,
                            max_zoom:                  params.max_zoom,
                            max_zoom_iterations:       params.max_zoom_iterations,
                            ..Default::default()
                        })),
                        input_file: Arc::new(RwLock::new(gyroflow_core::InputFile { url: if is_gf_data { String::new() } else { url.clone() }, project_file_url: None, image_sequence_start: 0, image_sequence_fps: 0.0, preset_name: None, preset_output_size: None })),
                        lens_profile_db: stabilizer.lens_profile_db.clone(),
                        ..Default::default()
                    };

                    *stab.smoothing.write() = smoothing;

                    let stab = Arc::new(stab);

                    let stab2 = stab.clone();
                    let loaded = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, render_options: RenderOptions| {
                        this.add_internal(job_id, stab2.clone(), render_options, additional_data2.clone(), QString::default());
                    });
                    let thumb_fetched = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, thumb: QString| {
                        update_model!(this, job_id, itm { itm.thumbnail_url = thumb; });
                    });
                    let apply_preset = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (preset, to_job_id): (String, u32)| {
                        this.apply_to_all(preset, additional_data3.clone(), to_job_id);
                        this.added(job_id);
                    });

                    core::run_threaded(move || {
                        let fetch_thumb = |video_url: &str, ratio: f64| -> Result<(), rendering::FFmpegError> {
                            let mut fetched = false;
                            if !crate::cli::will_run_in_console() { // Don't fetch thumbs in the CLI
                                let mut proc = rendering::VideoProcessor::from_file(video_url, false, 0, None)?;
                                proc.on_frame(move |_timestamp_us, input_frame, _output_frame, converter, _rate_control| {
                                    let sf = converter.scale(input_frame, ffmpeg_next::format::Pixel::RGBA, (50.0 * ratio).round() as u32, 50)?;

                                    if !fetched {
                                        thumb_fetched(util::image_data_to_base64(sf.plane_width(0), sf.plane_height(0), sf.stride(0) as u32, sf.data(0)));
                                        fetched = true;
                                    }

                                    Ok(())
                                });
                                proc.start_decoder_only(vec![(0.0, 50.0)], Arc::new(AtomicBool::new(true)))?;
                            }
                            Ok(())
                        };

                        if is_gf_data || filesystem::get_filename(&url).ends_with(".gyroflow") {
                            if !is_gf_data {
                                let video_url = || -> Option<String> {
                                    let data = filesystem::read(&url).ok()?;
                                    let obj: serde_json::Value = serde_json::from_slice(&data).ok()?;
                                    Some(obj.get("videofile")?.as_str()?.to_string())
                                }().unwrap_or_default();

                                if video_url.is_empty() {
                                    // It's a preset
                                    if let Ok(data) = filesystem::read_to_string(&url) {
                                        apply_preset((data, 0));
                                    } else {
                                        err(("An error occurred: %1".to_string(), format!("Unable to read the preset file {}", url)));
                                    }
                                    // The preset is applied to the already queued jobs, this job itself never enters the queue
                                    processing_failed(());
                                    return;
                                }
                            }

                            let result = if is_gf_data {
                                let mut is_preset = false;
                                stab.import_gyroflow_data(url.as_bytes(), true, None, |_|(), Arc::new(AtomicBool::new(false)), &mut is_preset, false)
                            } else {
                                stab.import_gyroflow_file(&url, true, |_|(), Arc::new(AtomicBool::new(false)), false)
                            };

                            match result {
                                Ok(obj) => {
                                    if is_gf_data {
                                        stab.input_file.write().project_file_url = queued_snapshot_project_file(&obj);
                                    }
                                    if let Some(out) = obj.get("output") {
                                        let out = &queued_color::restore(out, job_color.as_ref(), resolve_queue_bookmark);
                                        if let Ok(mut render_options2) = serde_json::from_value(out.clone()) as serde_json::Result<RenderOptions> {
                                            render_options2.update_from_json(out);
                                            loaded(render_options2);
                                        }
                                    }
                                    if let Some(out) = obj.get("videofile").and_then(|x| x.as_str()) {
                                        let ratio = {
                                            let params = stab.params.read();
                                            params.size.0 as f64 / params.size.1 as f64
                                        };

                                        if let Err(e) = fetch_thumb(out, ratio) {
                                            err(("An error occurred: %1".to_string(), e.to_string()));
                                        }
                                    }

                                    Self::update_sync_settings(&stab, &sync_options);
                                    if let Some(sync) = obj.get("synchronization").and_then(|x| x.as_object()) {
                                        if !sync.is_empty() {
                                            Self::update_sync_settings(&stab, &serde_json::Value::Object(sync.clone()));
                                        }
                                    }

                                    processing_done(());
                                },
                                Err(e) => {
                                    err(("An error occurred: %1".to_string(), format!("Error loading {}: {:?}", url, e)));
                                    processing_failed(());
                                }
                            }
                        } else if let Ok(info) = rendering::VideoProcessor::get_video_info(&url) {
                            ::log::debug!("Loaded {:?}", &info);

                            render_options.bitrate = render_options.bitrate.max(info.bitrate);
                            if !has_output_width {
                                render_options.output_width = info.width as usize;
                            }
                            if !has_output_height {
                                render_options.output_height = info.height as usize;
                            }
                            render_options.output_folder = Self::get_output_folder(&url, &render_options.output_folder);
                            render_options.output_filename = Self::get_output_filename(&url, &suffix, &render_options, override_ext.as_deref());

                            let ratio = info.width as f64 / info.height as f64;

                            if info.duration_ms > 0.0 && info.fps > 0.0 {

                                let video_size = (info.width as usize, info.height as usize);

                                stab.init_from_video_data(info.duration_ms, info.fps, info.frame_count, video_size);
                                stab.set_video_rotation(((360 - info.rotation) % 360) as f64);
                                stab.params.write().video_created_at = info.created_at;

                                stab.input_file.write().url = url.clone();

                                let is_main_video = gyro_url.is_empty();
                                let gyro_url = if !gyro_url.is_empty() { &gyro_url } else { &url };
                                {
                                    if let Ok(mut file) = filesystem::open_file(&gyro_url, false, false) {
                                        let filesize = file.size;
                                        let _ = stab.load_gyro_data(file.get_file(), filesize, &gyro_url, is_main_video, &Default::default(), |_|(), Arc::new(AtomicBool::new(false)));
                                    }
                                }

                                let camera_id = stab.camera_id.read();

                                let has_builtin_profile = {
                                    let gyro = stab.gyro.read();
                                    let file_metadata = gyro.file_metadata.read();
                                    file_metadata.lens_profile.as_ref().map(|y| y.is_object()).unwrap_or_default()
                                };

                                let id_str = camera_id.as_ref().map(|v| v.get_identifier_for_autoload()).unwrap_or_default();
                                if !id_str.is_empty() && !has_builtin_profile {
                                    let db = stab.lens_profile_db.read();
                                    if db.contains_id(&id_str) {
                                        match stab.load_lens_profile(&id_str) {
                                            Ok(_) => {
                                                let (fr, frd) = { let lens = stab.lens.read(); (lens.frame_readout_time, lens.frame_readout_direction) };
                                                if let Some(fr) = fr {
                                                    let mut params = stab.params.write();
                                                    params.frame_readout_time = fr.abs();
                                                    params.frame_readout_direction = frd.unwrap_or(if fr < 0.0 { ReadoutDirection::BottomToTop } else { ReadoutDirection::TopToBottom });
                                                }
                                            }
                                            Err(e) => {
                                                err(("An error occurred: %1".to_string(), e.to_string()));
                                                processing_failed(());
                                                return;
                                            }
                                        }
                                    }
                                }
                                if let Some(output_dim) = stab.lens.read().output_dimension.clone() {
                                    if !has_output_width {
                                        render_options.output_width = output_dim.w;
                                    }
                                    if !has_output_height {
                                        render_options.output_height = output_dim.h;
                                    }
                                }

                                stab.set_size(video_size.0, video_size.1);
                                stab.set_output_size(render_options.output_width, render_options.output_height);

                                stab.recompute_blocking();

                                // println!("{}", stab.export_gyroflow_data(true, serde_json::to_string(&render_options).unwrap_or_default()));

                                loaded(render_options);

                                Self::update_sync_settings(&stab, &sync_options);

                                // Apply default preset
                                let default_preset = gyroflow_core::lens_profile_database::LensProfileDatabase::get_path().join("default.gyroflow");
                                let default_preset2 = gyroflow_core::settings::data_dir().join("lens_profiles").join("default.gyroflow");
                                if let Ok(data) = std::fs::read_to_string(default_preset2) {
                                    apply_preset((data, job_id));
                                } else if let Ok(data) = std::fs::read_to_string(default_preset) {
                                    apply_preset((data, job_id));
                                }

                                if let Err(e) = fetch_thumb(&url, ratio) {
                                    err(("An error occurred: %1".to_string(), e.to_string()));
                                }

                                processing_done(());
                            } else {
                                err(("An error occurred: %1".to_string(), format!("Unable to determine the video duration ({} ms) or frame rate ({} fps).", info.duration_ms, info.fps)));
                                processing_failed(());
                            }
                        } else {
                            err(("An error occurred: %1".to_string(), "Unable to read the video file.".to_string()));
                            processing_failed(());
                        }
                    });
                    processing_started = true;
                }
            }
        }
        if processing_started {
            self.jobs_added.insert(job_id);
        } else {
            ::log::error!("[{:08x}] Invalid output parameters, the file was not added.", job_id);
        }

        job_id
    }

    fn do_autosync<F: Fn(f64) + Send + Sync + Clone + 'static>(stab: Arc<StabilizationManager>, processing_cb: F, input_file: &gyroflow_core::InputFile, cancel_flag: Arc<AtomicBool>, proc_height: i32) -> Result<(), String> {
        let (url, duration_ms) = {
            (stab.input_file.read().url.clone(), stab.params.read().duration_ms)
        };

        let (has_sync_points, has_accurate_timestamps) = {
            let gyro = stab.gyro.read();
            let md = gyro.file_metadata.read();
            (!gyro.get_offsets().is_empty(), md.has_accurate_timestamps && !url.to_ascii_lowercase().ends_with(".braw"))
        };
        let fps = stab.params.read().fps;

        let sync_settings = stab.lens.read().sync_settings.clone().unwrap_or_default();
        // Without motion data there's nothing to sync: the optical analysis measures it instead, as Auto sync does in the
        // app, see `optical_correction_requested`
        let has_motion = stab.gyro.read().has_motion();
        if has_motion && !has_sync_points && !has_accurate_timestamps && sync_settings.get("do_autosync").and_then(|v| v.as_bool()).unwrap_or_default() {
            // ----------------------------------------------------------------------------
            // --------------------------------- Autosync ---------------------------------
            processing_cb(0.01);
            use gyroflow_core::synchronization::{ AutosyncProcess, AutosyncResult };
            use gyroflow_core::synchronization;
            use crate::rendering::VideoProcessor;

            if let Ok(mut sync_params) = serde_json::from_value(sync_settings) as serde_json::Result<synchronization::SyncParams> {
                if sync_params.max_sync_points > 0 {
                    let mut timestamps_fract = stab.get_optimal_sync_points(sync_params.max_sync_points, sync_params.initial_offset * 1000.0);

                    if timestamps_fract.is_empty() || !sync_params.auto_sync_points {
                        let chunks = 1.0 / sync_params.max_sync_points as f64;
                        let start = chunks / 2.0;
                        timestamps_fract = (0..sync_params.max_sync_points).map(|i| start + (i as f64 * chunks)).collect();

                        if !sync_params.custom_sync_pattern.is_null() {
                            let v = Self::resolve_syncpoint_pattern(&sync_params.custom_sync_pattern, duration_ms, fps);
                            timestamps_fract = v.into_iter().filter(|v| *v <= duration_ms).map(|v| v / duration_ms).collect();
                        }
                    }

                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    let _prevent_system_sleep = keep_awake::inhibit_system("Gyroflow", "Autosyncing");
                    #[cfg(any(target_os = "ios", target_os = "android"))]
                    let _prevent_system_sleep = keep_awake::inhibit_display("Gyroflow", "Autosyncing");

                    sync_params.initial_offset     *= 1000.0; // s to ms
                    sync_params.time_per_syncpoint *= 1000.0; // s to ms
                    sync_params.search_size        *= 1000.0; // s to ms

                    let every_nth_frame = sync_params.every_nth_frame.max(1);

                    let size = stab.params.read().size;

                    if let Ok(mut sync) = AutosyncProcess::from_manager(&stab, &timestamps_fract, sync_params, "synchronize".into(), cancel_flag.clone()) {
                        let processing_cb2 = processing_cb.clone();
                        sync.on_progress(move |percent, _ready, _total| {
                            processing_cb2(percent);
                        });
                        let stab2 = stab.clone();
                        sync.on_finished(move |arg| {
                            if let AutosyncResult::Offsets(offsets) = arg {
                                let mut gyro = stab2.gyro.write();
                                gyro.prevent_recompute = true;
                                for x in offsets {
                                    ::log::info!("Setting offset at {:.4}: {:.4} (cost {:.4})", x.0, x.1, x.2);
                                    let new_ts = ((x.0 - x.1) * 1000.0) as i64;
                                    { // Check the offset
                                        let sync_data = stab2.sync_data.read();
                                        if !sync_data.rank.is_empty() {
                                            let index = ((x.0 - x.1) as f64 / (sync_data.ratio * 1000.0)).round() as usize;
                                            if index < sync_data.rank.len() && sync_data.rank[index] < 13.0 {
                                                continue;
                                            }
                                        }
                                    }
                                    // Remove existing offsets within 100ms range
                                    gyro.remove_offsets_near(new_ts, 100.0);
                                    gyro.set_offset(new_ts, x.1);
                                }
                                gyro.prevent_recompute = false;
                                gyro.adjust_offsets();
                                stab2.keyframes.write().update_gyro(&gyro);
                            }
                        });

                        let (sw, sh) = ((proc_height as f64 * (size.0 as f64 / size.1 as f64)).round() as u32, proc_height as u32);

                        let gpu_decoding = stab.gpu_decoding.load(SeqCst);

                        let mut frame_no = 0;
                        let mut abs_frame_no = 0;
                        let sync = Arc::new(sync);

                        let mut decoder_options = ffmpeg_next::Dictionary::new();
                        if proc_height > 0 {
                            decoder_options.set("scale", &format!("{}x{}", (proc_height * 16) / 9, proc_height));
                        }

                        if input_file.image_sequence_fps > 0.0 {
                            let fps = if input_file.image_sequence_fps.fract() > 0.1 {
                                ffmpeg_next::Rational::new((fps * 1001.0).round() as i32, 1001)
                            } else {
                                ffmpeg_next::Rational::new(fps.round() as i32, 1)
                            };
                            decoder_options.set("framerate", &format!("{}/{}", fps.numerator(), fps.denominator()));
                        }
                        if input_file.image_sequence_start > 0 {
                            decoder_options.set("start_number", &format!("{}", input_file.image_sequence_start));
                        }
                        if cfg!(target_os = "android") {
                            decoder_options.set("ndk_codec", "1");
                        }
                        ::log::debug!("Decoder options: {:?}", decoder_options);

                        match VideoProcessor::from_file(&url, gpu_decoding, 0, Some(decoder_options)) {
                            Ok(mut proc) => {
                                let frame_error = Arc::new(RwLock::new(None));
                                let callback_error = frame_error.clone();
                                let sync2 = sync.clone();
                                proc.on_frame(move |timestamp_us, input_frame, _output_frame, converter, _rate_control| {
                                    if abs_frame_no % every_nth_frame == 0 {
                                        match converter.scale(input_frame, ffmpeg_next::format::Pixel::GRAY8, sw, sh) {
                                            Ok(small_frame) => {
                                                let (width, height, stride, pixels) = (small_frame.plane_width(0), small_frame.plane_height(0), small_frame.stride(0), small_frame.data(0));

                                                sync2.feed_frame(timestamp_us, frame_no, width, height, stride, pixels);
                                            },
                                            Err(e) => {
                                                *callback_error.write() = Some(e.to_string());
                                                return Err(e);
                                            }
                                        }
                                        frame_no += 1;
                                    }
                                    abs_frame_no += 1;
                                    Ok(())
                                });
                                let decode = proc.start_decoder_only(sync.get_ranges(), cancel_flag);
                                sync.finished_feeding_frames();
                                decode.map_err(|e| e.to_string())?;
                                if let Some(message) = frame_error.write().take() {
                                    return Err(message);
                                };
                            }
                            Err(error) => {
                                return Err(error.to_string());
                            }
                        };
                    } else {
                        return Err("Invalid autosync parameters".into());
                    }

                    stab.recompute_blocking();
                }
            }
            processing_cb(1.0);
            // --------------------------------- Autosync ---------------------------------
            // ----------------------------------------------------------------------------
        }
        Ok(())
    }

    /// Whether the job's synchronization settings ask for "Analyze image optically" (`do_optical_correction`, from the
    /// CLI's --optical-correction or a preset), with a file without motion data asking for it with autosync too. Applies
    /// `ignore_file_motion` and `optical_correction_strength` along with it
    fn optical_correction_requested(stab: &StabilizationManager) -> bool {
        let sync_settings = stab.lens.read().sync_settings.clone().unwrap_or_default();
        let flag = |key: &str| sync_settings.get(key).and_then(|v| v.as_bool()).unwrap_or_default();
        let requested = flag("do_optical_correction") || flag("ignore_file_motion");
        if !requested && !(flag("do_autosync") && !stab.gyro.read().has_motion()) { return false; }
        if let Some(strength) = sync_settings.get("optical_correction_strength").and_then(|v| v.as_f64()) {
            stab.set_optical_correction_strength(strength);
        }
        if flag("ignore_file_motion") {
            stab.set_ignore_file_motion(true);
        }
        true
    }

    /// "Analyze image optically" before the render, see `optical_correction_requested`, with the job's cancel and pause.
    /// Where it only corrects the file's motion data, a render without it is still one with that data as it is, so a
    /// failed analysis only goes to the log. Where it's all the motion there is (a file without any, or with its own
    /// ignored) the render would come out unstabilized: that fails the job instead
    fn do_optical_correction<F: Fn(f64) + Send + Sync + Clone + 'static>(stab: &StabilizationManager, processing_cb: F, cancel_flag: Arc<AtomicBool>, pause_flag: Arc<AtomicBool>) -> Result<(), String> {
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let _prevent_system_sleep = keep_awake::inhibit_system("Gyroflow", "Analyzing the video");
        processing_cb(0.01);
        let cb = processing_cb.clone();
        let result = rendering::analyze_optically(stab, cancel_flag.clone(), Some(pause_flag), move |percent, _, _| cb(percent));
        // Done either way: the queue only starts jobs whose processing isn't halfway
        processing_cb(1.0);
        match result {
            Ok(()) => {
                let info = stab.optical_correction_info();
                ::log::info!("Optical correction: measured in {} of {} frames, correction {:.3} deg", info["measured_frames"], info["frames"], info["rms_deg"].as_f64().unwrap_or_default());
                Ok(())
            },
            Err(e) if cancel_flag.load(SeqCst) || !stab.gyro.read().has_motion() => Err(format!("Optical analysis failed: {e}")),
            Err(e) => {
                ::log::error!("Optical analysis failed, rendering with the motion data as it is: {e}");
                Ok(())
            },
        }
    }

    pub fn apply_to_all(&mut self, data: String, additional_data: String, to_job_id: u32) {
        ::log::debug!("Applying preset {}", &data);
        let data_parsed: serde_json::Result<serde_json::Value> = serde_json::from_str(&data);
        let mut new_output_options = None;
        if let Ok(obj) = &data_parsed {
            if let Some(output) = obj.get("output") {
                new_output_options = Some(output.clone());
            }
        }
        let processing_done = util::qt_queued_callback_mut(QPointer::from(self as &Self), |this, job_id: u32| {
            this.processing_done(job_id, true);
        });
        let err = util::qt_queued_callback_mut(QPointer::from(self as &Self), move |this, (job_id, msg): (u32, String)| {
            this.error(job_id, QString::from(msg), QString::default(), QString::default());
        });
        ::log::debug!("new_output_options: {:?}", &new_output_options);
        let data = data.as_bytes();
        let data_vec = data.to_vec();
        let check_gui_output = self.checks_video_output() && !crate::cli::will_run_in_console();
        let mut q = self.queue.borrow_mut();
        for (job_id, job) in self.jobs.iter_mut() {
            if to_job_id > 0 && *job_id != to_job_id { continue; }
            if job.queue_index < q.row_count() as usize {
                let mut itm = q[job.queue_index].clone();
                if itm.status == JobStatus::Queued {
                    let mut sync_options = serde_json::Value::default();
                    if let Ok(additional_data) = serde_json::from_str(&additional_data) as serde_json::Result<serde_json::Value> {
                        if let Some(sync) = additional_data.get("synchronization") {
                            sync_options = sync.clone();
                        }
                    }
                    if let Ok(obj) = &data_parsed {
                        if let Some(sync) = obj.get("synchronization") {
                            sync_options = sync.clone();
                        }
                    }
                    let job_id = *job_id;
                    let previous_output = (job.render_options.output_folder.clone(), Self::output_names(job));
                    if let Some(ref new_output_options) = new_output_options {
                        let override_ext = new_output_options.get("output_extension").and_then(|x| x.as_str());
                        job.render_options.update_from_json(new_output_options);
                        job.render_options.output_folder = Self::get_output_folder(&itm.input_file.to_string(), &job.render_options.output_folder);
                        job.render_options.output_filename = Self::get_output_filename(&itm.input_file.to_string(), &self.default_suffix.to_string(), &job.render_options, override_ext);
                        itm.export_settings = QString::from(job.render_options.settings_string(job.stab.params.read().fps));
                        itm.output_filename = QString::from(job.render_options.output_filename.as_str());
                        itm.output_folder   = QString::from(job.render_options.output_folder.as_str());
                        itm.display_output_path = QString::from(filesystem::display_folder_filename(job.render_options.output_folder.as_str(), job.render_options.output_filename.as_str()));
                    }

                    let mut is_preset = false;
                    if let Err(e) = job.stab.import_gyroflow_data(&data_vec, true, None, |_|(), Arc::new(AtomicBool::new(false)), &mut is_preset, false) {
                        ::log::error!("Failed to update queue stab data: {:?}", e);
                    }

                    if previous_output.0 != job.render_options.output_folder || previous_output.1 != Self::output_names(job) {
                        job.render_options.overwrite_existing_output = false;
                    }
                    if check_gui_output && !job.render_options.overwrite_existing_output && Self::job_output_exists_on_disk(job) {
                        let msg = Self::output_exists_message(job);
                        itm.error_string = msg.clone();
                        itm.status = JobStatus::Error;
                        err((job_id, msg.to_string()));
                    }

                    Self::update_sync_settings(&job.stab, &sync_options);
                    job.project_data = Self::get_gyroflow_data_internal(&job.stab, &job.additional_data, &job.render_options);
                    processing_done(job_id);

                    q.change_line(job.queue_index, itm);
                }
            }
        }
    }

    fn checks_video_output(&self) -> bool {
        !self.raw_stdout && matches!(self.export_project, 0 | 4)
            && self.export_metadata.is_none() && self.export_stmap.is_none()
    }

    fn output_exists_message(job: &Job) -> QString {
        QString::from(format!("file_exists:{}", serde_json::json!({
            "filename": job.render_options.output_filename,
            "folder": job.render_options.output_folder,
        })))
    }

    fn output_names(job: &Job) -> Vec<String> {
        let options = &job.render_options;
        output_names::all(&options.output_filename, options.export_trims_separately, job.stab.params.read().trim_ranges.len())
    }

    fn output_exists_on_disk(folder: &str, names: &[String]) -> bool {
        if names.iter().any(|name| filesystem::exists_in_folder(folder, name)) {
            return true;
        }
        names.iter().any(|name| output_names::is_sequence(name)) &&
            filesystem::list_folder(folder).iter().any(|(filename, _)| {
                names.iter().any(|name| output_names::matches(name, filename))
            })
    }

    fn overlaps_source(&self, folder: &str, names: &[String]) -> bool {
        let outputs: Vec<_> = names.iter().map(|name| filesystem::get_file_url(folder, name, false)).collect();
        self.jobs.values().any(|job| {
            let input = job.stab.input_file.read();
            let gyro_url = &job.stab.gyro.read().file_url;
            let protected = [input.url.as_str(), input.project_file_url.as_deref().unwrap_or(""), gyro_url, &job.render_options.lut_url];
            protected.iter().filter(|url| !url.is_empty()).any(|url| {
                outputs.iter().any(|out| util::same_file_url(out, url)) ||
                    (util::same_file_url(folder, &filesystem::get_folder(url)) &&
                        names.iter().any(|name| output_names::conflict(name, &filesystem::get_filename(url))))
            })
        })
    }

    fn job_output_exists_on_disk(job: &Job) -> bool {
        Self::output_exists_on_disk(&job.render_options.output_folder, &Self::output_names(job))
    }

    fn file_exists_in_folder(&self, folder: QUrl, filename: QString, separate_trims: bool, job_id: u32) -> bool {
        let folder = util::qurl_to_encoded(folder);
        let (separate_trims, trim_count) = if let Some(job) = self.jobs.get(&job_id) {
            (job.render_options.export_trims_separately, job.stab.params.read().trim_ranges.len())
        } else {
            (separate_trims, self.stabilizer.params.read().trim_ranges.len())
        };
        let names = output_names::all(&filename.to_string(), separate_trims, trim_count);
        let current_job = if job_id > 0 { job_id } else { self.editing_job_id };
        Self::output_exists_on_disk(&folder, &names) || self.jobs.iter().any(|(id, job)| {
            *id != current_job && job.render_options.output_folder == folder &&
                Self::output_names(job).iter().any(|existing| names.iter().any(|name| {
                    output_names::conflict(existing, name)
                }))
        })
    }

    fn get_default_encoder(&self, codec: String, gpu: bool) -> String {
        rendering::get_default_encoder(&codec, gpu)
    }
    fn get_encoder_options(&self, encoder: String) -> String {
        rendering::get_encoder_options(&encoder)
    }
    fn get_next_item_id(&self, job_id: u32) -> u32 {
        let q = self.queue.borrow();
        let mut qiter = q.iter();
        while let Some(itm) = qiter.next() {
            if job_id == itm.job_id {
                return qiter.next().map(|itm| itm.job_id).unwrap_or(0);
            }
        }
        0
    }
    fn get_prev_item_id(&self, job_id: u32) -> u32 {
        let q = self.queue.borrow();
        let mut qiter = q.iter();
        let mut prev_id = 0;
        while let Some(itm) = qiter.next() {
            if job_id == itm.job_id {
                return prev_id;
            }
            prev_id = itm.job_id;
        }
        0
    }

    // Keep in sync with Synchronization.qml
    fn resolve_syncpoint_pattern(o: &serde_json::Value, duration: f64, fps: f64) -> Vec<f64> {
        fn resolve_duration_to_ms(d: &serde_json::Value, fps: f64) -> Option<f64> {
            if !d.is_number() && !d.is_string() { return None; }
                 if d.is_string() && d.as_str()?.ends_with("ms") { d.as_str()?.strip_suffix("ms")?.parse::<f64>().ok() }
            else if d.is_string() && d.as_str()?.ends_with('s')  { d.as_str()?.strip_suffix('s')?.parse::<f64>().ok().map(|x| x * 1000.0) }
            else if d.is_string() { d.as_str()?.parse::<f64>().ok().map(|x| (x / fps) * 1000.0) }
            else { d.as_f64().map(|x| (x / fps) * 1000.0) }
        }
        fn resolve_item(x: &serde_json::Value, duration: f64, fps: f64) -> Vec<f64> {
            if let Some(x) = x.as_object() {
                let start = x.get("start").and_then(|y| resolve_duration_to_ms(y, fps)).unwrap_or_default();
                let interval = x.get("interval").and_then(|y| resolve_duration_to_ms(y, fps)).unwrap_or(duration);
                let gap = x.get("gap").and_then(|y| resolve_duration_to_ms(y, fps)).unwrap_or_default();
                let mut out = Vec::new();
                let mut i = start;
                while i < duration {
                    out.push(i - gap / 2.0);
                    if gap > 0.0 {
                        out.push(i + gap / 2.0);
                    }
                    i += interval;
                }
                out
            } else {
                Vec::new()
            }
        }

        let mut timestamps = Vec::new();
        if let Some(array) = o.as_array() {
            for x in array {
                timestamps.append(&mut resolve_item(x, duration, fps));
            }
        } else if o.is_object() {
            timestamps.append(&mut resolve_item(o, duration, fps));
        }
        timestamps.sort_by(|a, b| a.total_cmp(b));

        timestamps
    }

    fn update_sync_settings(stab: &StabilizationManager, sync_options: &serde_json::Value) {
        let mut sync_settings = stab.lens.read().sync_settings.clone().unwrap_or(sync_options.clone());
        if sync_settings.is_object() && sync_options.is_object() {
            crate::core::util::merge_json(&mut sync_settings, sync_options);
        }
        if sync_settings.is_object() && !sync_settings.as_object().unwrap().is_empty() {
            stab.lens.write().sync_settings = Some(sync_settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_backed_jobs_capture_their_own_snapshot_without_saving_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("shared.gyroflow");
        std::fs::write(&project, "existing project must stay unchanged").unwrap();
        let project_url = filesystem::path_to_url(project.to_str().unwrap());
        let stab = StabilizationManager::default();
        stab.input_file.write().project_file_url = Some(project_url.clone());
        stab.params.write().duration_ms = 10_000.0;
        let snapshot = |range, fov, folder: &str, filename: &str, codec: &str| {
            let mut params = stab.params.write();
            params.fov = fov;
            params.trim_ranges = vec![range];
            drop(params);
            let options = RenderOptions {
                output_folder: folder.into(), output_filename: filename.into(), codec: codec.into(),
                ..Default::default()
            };
            let project = RenderQueue::get_gyroflow_data_internal(&stab, "{}", &options).unwrap();
            serde_json::from_str::<serde_json::Value>(&project).unwrap()
        };

        let first = snapshot((0.1, 0.3), 0.9, "file:///first/", "a.mov", "ProRes");
        let second = snapshot((0.4, 0.8), 1.2, "file:///second/", "b.mp4", "H.264/AVC");
        assert_eq!(first["trim_ranges_ms"], serde_json::json!([[1000.0, 3000.0]]));
        assert_eq!(second["trim_ranges_ms"], serde_json::json!([[4000.0, 8000.0]]));
        for (snapshot, fov, folder, filename, codec) in [
            (first, 0.9, "file:///first/", "a.mov", "ProRes"),
            (second, 1.2, "file:///second/", "b.mp4", "H.264/AVC"),
        ] {
            assert_eq!(snapshot["stabilization"]["fov"], fov);
            assert_eq!(snapshot["output"]["output_folder"], folder);
            assert_eq!(snapshot["output"]["output_filename"], filename);
            assert_eq!(snapshot["output"]["codec"], codec);
            assert!(snapshot.get("project_file").is_none());
            assert!(queued_snapshot_project_file(&snapshot).is_some());
        }
        assert_eq!(std::fs::read_to_string(project).unwrap(), "existing project must stay unchanged");
    }
}
