// SPDX-License-Identifier: GPL-3.0-or-later

use serde_json::{Map, Value, json};

// A project reference is for explicit saves while editing a queued job.
// Render and edit input always come from the embedded project data itself.
const PROJECT_REFERENCE: &str = "queue_project_reference";

pub fn snapshot_settings(
    additional_data: &str,
    output: Value,
    project_file: Option<&str>,
    create_bookmark: impl Fn(&str) -> Option<String>,
) -> String {
    let mut settings =
        serde_json::from_str::<Map<String, Value>>(additional_data).unwrap_or_default();
    settings.remove("project_file");
    settings.remove("project_file_bookmark");
    settings.remove("queued_color");
    settings.insert("output".into(), output);
    settings.remove(PROJECT_REFERENCE);
    if let Some(url) = project_file.filter(|url| !url.is_empty()) {
        settings.insert(
            PROJECT_REFERENCE.into(),
            json!({ "url": url, "bookmark": create_bookmark(url) }),
        );
    }
    Value::Object(settings).to_string()
}

pub fn project_file(
    project: &Value,
    resolve_bookmark: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let reference = project.get(PROJECT_REFERENCE)?;
    let url = reference
        .get("url")?
        .as_str()
        .filter(|url| !url.is_empty())?;
    reference
        .get("bookmark")
        .and_then(Value::as_str)
        .filter(|bookmark| !bookmark.is_empty())
        .and_then(resolve_bookmark)
        .filter(|resolved| !resolved.is_empty())
        .or_else(|| Some(url.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_jobs_from_one_project_keep_their_render_and_stabilization_settings() {
        let mutable_project = "file:///projects/flight.gyroflow";
        let make_job = |trim: Value, fov: f64, folder: &str, filename: &str, codec: &str| {
            let output =
                json!({ "output_folder": folder, "output_filename": filename, "codec": codec });
            let additional = json!({ "trim_ranges_ms": trim, "stabilization": { "fov": fov }, "output": { "codec": "old" } });
            snapshot_settings(
                &additional.to_string(),
                output,
                Some(mutable_project),
                |_| Some("bookmark".into()),
            )
        };
        let queue = [
            make_job(
                json!([[1000, 3000]]),
                0.9,
                "file:///a/",
                "first.mov",
                "ProRes",
            ),
            make_job(
                json!([[4000, 7000], [8000, 9000]]),
                1.2,
                "file:///b/",
                "second.mp4",
                "H.264/AVC",
            ),
        ];
        let restored: Vec<Value> = queue
            .iter()
            .map(|job| serde_json::from_str(job).unwrap())
            .collect();
        assert_eq!(
            restored[0]["output"],
            json!({ "output_folder": "file:///a/", "output_filename": "first.mov", "codec": "ProRes" })
        );
        assert_eq!(
            restored[1]["output"],
            json!({ "output_folder": "file:///b/", "output_filename": "second.mp4", "codec": "H.264/AVC" })
        );
        assert_eq!(restored[0]["trim_ranges_ms"], json!([[1000, 3000]]));
        assert_eq!(
            restored[1]["trim_ranges_ms"],
            json!([[4000, 7000], [8000, 9000]])
        );
        assert_eq!(restored[0]["stabilization"]["fov"], json!(0.9));
        assert_eq!(restored[1]["stabilization"]["fov"], json!(1.2));
        for job in restored {
            assert!(job.get("project_file").is_none());
            assert_eq!(
                project_file(&job, |_| None).as_deref(),
                Some(mutable_project)
            );
            assert_eq!(
                project_file(&job, |_| Some("file:///moved.gyroflow".into())).as_deref(),
                Some("file:///moved.gyroflow")
            );
        }
    }
}
