// SPDX-License-Identifier: GPL-3.0-or-later

pub fn for_trim(filename: &str, trim_count: usize, trim_index: Option<usize>) -> String {
    let Some(index) = trim_index.filter(|_| trim_count > 1) else {
        return filename.to_owned();
    };
    let suffix = format!("-{:03}", index + 1);
    match filename.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem}{suffix}.{extension}"),
        None => format!("{filename}{suffix}"),
    }
}

pub fn all(filename: &str, separate: bool, trim_count: usize) -> Vec<String> {
    if separate && trim_count > 1 {
        (0..trim_count)
            .map(|index| for_trim(filename, trim_count, Some(index)))
            .collect()
    } else {
        vec![filename.to_owned()]
    }
}

struct SequenceName {
    prefix: String,
    suffix: String,
    width: usize,
}

/// Image2 expands %d, zero-padded %Nd and %% for a literal percent.
/// A single frame field keeps conflict checks deterministic.
fn parse_sequence(name: &str) -> Result<Option<SequenceName>, &'static str> {
    let mut text = String::new();
    let mut prefix = None;
    let mut width = 0;
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            text.push(ch);
            continue;
        }
        let mut digits = 0usize;
        while let Some(ch) = chars.next_if(|ch| ch.is_ascii_digit()) {
            digits = digits * 10 + (ch as usize - '0' as usize);
            if digits > 255 {
                return Err("Image sequence frame padding exceeds 255 characters");
            }
        }
        match chars.next() {
            Some('%') => text.push('%'),
            Some('d') if prefix.is_none() => {
                prefix = Some(std::mem::take(&mut text));
                width = digits;
            }
            Some('d') => return Err("Use one frame number placeholder per image sequence filename"),
            _ => return Err("Use %d or %03d for a frame number and %% for a literal percent"),
        }
    }
    Ok(prefix.map(|prefix| SequenceName { prefix, suffix: text, width }))
}

pub fn is_sequence(name: &str) -> bool {
    matches!(parse_sequence(name), Ok(Some(_)))
}

pub fn validate_image_name(name: &str) -> Result<(), &'static str> {
    if name.contains(['/', '\\']) {
        return Err("Use output_folder for the image sequence directory");
    }
    parse_sequence(name).map(|_| ())
}

pub fn matches(pattern: &str, filename: &str) -> bool {
    // Check conservatively on platforms where the default filesystem ignores case.
    #[cfg(any(target_os = "macos", windows))]
    let (pattern, filename) = (&*pattern.to_lowercase(), &*filename.to_lowercase());
    if pattern == filename {
        return true;
    }
    let Ok(Some(sequence)) = parse_sequence(pattern) else { return false; };
    let Some(number) = filename.strip_prefix(&sequence.prefix).and_then(|rest| rest.strip_suffix(&sequence.suffix)) else {
        return false;
    };
    if !number.bytes().all(|digit| digit.is_ascii_digit()) {
        return false;
    }
    let significant = number.trim_start_matches('0');
    !significant.is_empty() && number.len() == sequence.width.max(significant.len())
}

pub fn conflict(first: &str, second: &str) -> bool {
    if matches(first, second) || matches(second, first) {
        return true;
    }
    #[cfg(any(target_os = "macos", windows))]
    let (first, second) = (&*first.to_lowercase(), &*second.to_lowercase());
    if let (Ok(Some(first)), Ok(Some(second))) = (parse_sequence(first), parse_sequence(second)) {
        first.prefix == second.prefix && first.suffix == second.suffix
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_separate_trims_use_numbered_outputs() {
        assert_eq!(all("flight.mp4", false, 2), ["flight.mp4"]);
        assert_eq!(all("flight.mp4", true, 1), ["flight.mp4"]);
        assert_eq!(
            all("flight.mp4", true, 2),
            ["flight-001.mp4", "flight-002.mp4"]
        );
        assert_eq!(all("flight", true, 2), ["flight-001", "flight-002"]);
        assert_eq!(for_trim("flight.v2.mp4", 2, Some(1)), "flight.v2-002.mp4");
    }

    #[test]
    fn separate_image_sequences_conflict_with_any_rendered_frame() {
        let names = all("flight_%05d.png", true, 2);
        assert!(matches(&names[0], "flight_01234-001.png"));
        assert!(matches(&names[1], "flight_100000-002.png"));
        assert!(!matches(&names[0], "flight_01234-002.png"));
        assert!(!matches(&names[0], "flight_abcde-001.png"));
    }

    #[test]
    fn recognizes_only_filenames_the_image_muxer_can_expand() {
        assert!(matches("frame%d.png", "frame98.png"));
        assert!(!matches("frame%d.png", "frame098.png"));
        assert!(!matches("frame%d.png", "frame0.png"));
        assert!(matches("frame%03d.png", "frame098.png"));
        assert!(!matches("frame%03d.png", "frame98.png"));
        assert!(matches("frame%03d.png", "frame1234.png"));
        assert!(matches("flown_100%%_%03d.png", "flown_100%_012.png"));
        assert!(!matches("flown_100%%_%03d.png", "flown_100%%_012.png"));
        assert!(!is_sequence("literal_%%05d.png"));
        assert!(validate_image_name("frame%03d_%d.png").is_err());
        assert!(validate_image_name("frame%s.png").is_err());
        assert!(conflict("flight_%03d.png", "flight_%05d.png"));
        assert!(!conflict("flight_%03d-001.png", "flight_%05d-002.png"));
    }
}
