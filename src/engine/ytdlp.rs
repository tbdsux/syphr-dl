//! Looks up a page with `yt-dlp -J` and turns its format list into a few choices a person can pick, or a
//! playlist into its videos, then runs the chosen download.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{LazyLock, RwLock, atomic::Ordering::Relaxed},
};

use gpui_kit::SharedString;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::names::{file_name_of, move_file, partial_dir, sanitize, unique_path};
use super::{Request, Shared, err, proxy};

/// shortcut: a fixed host list decides when to ask yt-dlp; switch to `yt-dlp --simulate` probing if users need more sites.
const HOSTS: [&str; 7] =
    ["youtube.com", "youtu.be", "vimeo.com", "twitch.tv", "soundcloud.com", "dailymotion.com", "x.com"];

pub fn handles(url: &str) -> bool {
    let host = url.split('/').nth(2).unwrap_or_default().to_lowercase();
    HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// The user's yt-dlp settings, applied to lookups and downloads started from now on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// `h264`, `vp9`, `av1`, or anything else for no preference.
    pub codec: String,
    /// `mp4` or `mkv` for every video download, or anything else for yt-dlp's choice.
    pub container: String,
    /// `mp3`, `m4a`, `opus`, `flac` or `wav` to convert audio-only downloads to, or anything else to keep the site's.
    pub audio: String,
    /// Passed before Syphr's own arguments, so those win where they clash.
    pub extra_args: Vec<String>,
}

static OPTIONS: LazyLock<RwLock<Options>> = LazyLock::new(Default::default);

pub fn set_options(options: Options) {
    *OPTIONS.write().unwrap() = options;
}

fn options() -> Options {
    OPTIONS.read().unwrap().clone()
}

impl Options {
    fn container(&self) -> Option<&str> {
        matches!(self.container.as_str(), "mp4" | "mkv").then_some(self.container.as_str())
    }

    fn audio(&self) -> Option<&str> {
        matches!(self.audio.as_str(), "mp3" | "m4a" | "opus" | "flac" | "wav").then_some(self.audio.as_str())
    }

    fn prefers(&self, vcodec: Option<&str>) -> bool {
        let c = vcodec.unwrap_or_default();
        match self.codec.as_str() {
            "h264" => c.starts_with("avc") || c.starts_with("h264"),
            "vp9" => c.starts_with("vp9") || c.starts_with("vp09"),
            "av1" => c.starts_with("av01"),
            _ => false,
        }
    }
}

/// Splits like a shell would for plain words and quotes; no escapes or variables.
pub fn split_args(text: &str) -> Vec<String> {
    let (mut args, mut cur, mut quote, mut started) = (Vec::new(), String::new(), None, false);
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => (quote, started) = (Some(c), true),
            (None, c) if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(cur);
    }
    args
}

#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub title: SharedString,
    pub uploader: Option<SharedString>,
    pub duration_secs: Option<u64>,
    pub options: Vec<FormatOption>,
}

/// What a link turned out to be.
pub enum Page {
    Video(VideoInfo),
    Playlist(PlaylistInfo),
}

#[derive(Clone, Debug)]
pub struct PlaylistInfo {
    pub title: SharedString,
    pub uploader: Option<SharedString>,
    /// Each video's link and title, in playlist order.
    pub entries: Vec<(String, SharedString)>,
}

/// Choices for a whole playlist as (label, `-f` selector), since its videos aren't looked up one by one.
pub const PLAYLIST_FORMATS: [(&str, &str); 4] = [
    ("Best quality", "bv*+ba/b"),
    ("1080p", "bv*[height<=1080]+ba/b[height<=1080]"),
    ("720p", "bv*[height<=720]+ba/b[height<=720]"),
    ("Audio only", "ba[ext=m4a]/ba"),
];

/// A YouTube video opened from a playlist (`watch?v=…&list=…`), which `probe` can look up either way.
pub fn in_playlist(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        let host = u.host_str().unwrap_or_default();
        (host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com"))
            && u.query_pairs().any(|(key, _)| key == "list")
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormatOption {
    pub label: SharedString,
    pub detail: SharedString,
    /// Passed to `yt-dlp -f`.
    pub selector: String,
    pub size_bytes: Option<u64>,
    pub audio_only: bool,
}

#[derive(Deserialize)]
struct RawInfo {
    #[serde(rename = "_type")]
    kind: Option<String>,
    title: Option<String>,
    uploader: Option<String>,
    duration: Option<f64>,
    #[serde(default)]
    formats: Vec<RawFormat>,
    #[serde(default)]
    entries: Vec<RawEntry>,
}

/// A playlist entry from `--flat-playlist`.
#[derive(Deserialize)]
struct RawEntry {
    url: Option<String>,
    title: Option<String>,
}

#[derive(Deserialize)]
struct RawFormat {
    format_id: String,
    ext: String,
    height: Option<u32>,
    fps: Option<f64>,
    vcodec: Option<String>,
    acodec: Option<String>,
    filesize: Option<u64>,
    filesize_approx: Option<u64>,
    abr: Option<f64>,
}

impl RawFormat {
    fn size(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }
    fn has_video(&self) -> bool {
        self.vcodec.as_deref().is_some_and(|c| c != "none") && self.height.is_some()
    }
    fn has_audio(&self) -> bool {
        self.acodec.as_deref().is_some_and(|c| c != "none")
    }
}

/// Blocking: run it on a background executor. `playlist` looks up the playlist a video was opened from instead.
pub fn probe(bin: &str, url: &str, playlist: bool) -> Result<Page, String> {
    let options = options();
    let mut cmd = Command::new(bin);
    cmd.args(&options.extra_args);
    if let Some(proxy) = proxy()? {
        cmd.arg("--proxy").arg(proxy);
    }
    // Flat, so a playlist lists its videos without looking up each one.
    let scope = if playlist { "--yes-playlist" } else { "--no-playlist" };
    let output =
        cmd.args(["-J", "--flat-playlist", scope, "--no-warnings", url]).output().map_err(|err| match err.kind() {
            ErrorKind::NotFound => {
                format!("Couldn't find “{bin}”. Install the required tools to download from this site.")
            }
            _ => format!("Couldn't run {bin}: {err}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error");
        return Err(reason.trim_start_matches("ERROR: ").to_string());
    }
    parse(&String::from_utf8_lossy(&output.stdout), &options)
}

pub fn parse(json: &str, prefs: &Options) -> Result<Page, String> {
    let raw: RawInfo =
        serde_json::from_str(json).map_err(|err| format!("yt-dlp returned data Syphr can't read: {err}"))?;
    if raw.kind.as_deref() == Some("playlist") {
        let entries: Vec<_> = raw
            .entries
            .into_iter()
            .filter_map(|e| {
                let url = e.url.filter(|url| crate::links::is_web_link(url))?;
                let title = e.title.unwrap_or_else(|| url.clone()).into();
                Some((url, title))
            })
            .collect();
        if entries.is_empty() {
            return Err("yt-dlp found no videos in this playlist.".into());
        }
        let title = raw.title.unwrap_or_else(|| "Playlist".into()).into();
        return Ok(Page::Playlist(PlaylistInfo { title, uploader: raw.uploader.map(Into::into), entries }));
    }

    let audio_only = || raw.formats.iter().filter(|f| f.has_audio() && !f.has_video());
    let best_audio = best_of(audio_only());

    // Best video stream per height, highest first.
    let mut by_height: BTreeMap<u32, &RawFormat> = BTreeMap::new();
    for f in raw.formats.iter().filter(|f| f.has_video()) {
        let height = f.height.unwrap_or_default();
        let rank = |f: &RawFormat| (prefs.prefers(f.vcodec.as_deref()), f.fps.unwrap_or(0.), f.size().unwrap_or(0));
        let better = by_height.get(&height).is_none_or(|cur| rank(f) > rank(cur));
        if better {
            by_height.insert(height, f);
        }
    }

    let mut options = Vec::new();
    for (height, f) in by_height.iter().rev() {
        // Audio in the same container family merges without falling back to mkv.
        let audio = if f.has_audio() {
            None
        } else {
            best_of(audio_only().filter(|a| merged_ext(&f.ext, &a.ext) == f.ext)).or(best_audio)
        };
        let audio_size = match audio {
            Some(a) => a.size(),
            None => Some(0),
        };
        let size = f.size().zip(audio_size).map(|(v, a)| v + a);
        let fps = f.fps.filter(|fps| *fps > 30.).map(|fps| format!("{fps:.0}")).unwrap_or_default();
        // Exact format ids, so the file matches what the label promised.
        let (selector, ext) = match audio {
            Some(a) => (format!("{}+{}", f.format_id, a.format_id), merged_ext(&f.ext, &a.ext)),
            None => (f.format_id.clone(), f.ext.as_str()),
        };
        let ext = prefs.container().unwrap_or(ext);
        options.push(FormatOption {
            label: format!("{height}p{fps}").into(),
            detail: describe(ext, size),
            selector: format!("{selector}/b[height={height}]"),
            size_bytes: size,
            audio_only: false,
        });
    }
    if let Some(best) = options.first() {
        let best = FormatOption { label: "Best quality".into(), ..best.clone() };
        options.insert(0, best);
    }
    if let Some(audio) = best_audio {
        let kbps = audio.abr.map(|abr| format!(" · {abr:.0} kbps")).unwrap_or_default();
        options.push(FormatOption {
            label: "Audio only".into(),
            detail: format!("{}{kbps}", describe(prefs.audio().unwrap_or(&audio.ext), audio.size())).into(),
            selector: format!("ba[ext={}]/ba", audio.ext),
            size_bytes: audio.size(),
            audio_only: true,
        });
    }
    if options.is_empty() {
        return Err("yt-dlp found no downloadable formats for this link.".into());
    }

    Ok(Page::Video(VideoInfo {
        title: raw.title.unwrap_or_default().into(),
        uploader: raw.uploader.map(Into::into),
        duration_secs: raw.duration.map(|d| d as u64),
        options,
    }))
}

fn best_of<'a>(audio: impl Iterator<Item = &'a RawFormat>) -> Option<&'a RawFormat> {
    audio.max_by(|a, b| a.abr.unwrap_or(0.).total_cmp(&b.abr.unwrap_or(0.)))
}

/// The container yt-dlp merges video and audio into by default.
fn merged_ext<'a>(video: &'a str, audio: &str) -> &'a str {
    match (video, audio) {
        ("mp4", "m4a" | "mp4") | ("webm", "webm") => video,
        _ => "mkv",
    }
}

fn describe(ext: &str, size: Option<u64>) -> SharedString {
    match size {
        Some(size) => format!("{} · ~{}", ext.to_uppercase(), crate::download::format_bytes(size)),
        None => format!("{} · size unknown", ext.to_uppercase()),
    }
    .into()
}

pub(super) async fn run_ytdlp(request: &Request, selector: &str, shared: &Shared) -> Result<PathBuf, String> {
    // Up front, like direct downloads, so a typed folder doesn't fail the move after the whole download.
    fs::create_dir_all(&request.folder).map_err(|e| format!("Can't use {}: {e}", request.folder.display()))?;
    let options = options();
    // Audio-only selectors start with `ba`; remuxing would turn them into video containers.
    let audio_only = selector.starts_with("ba");
    let convert = options.audio().filter(|_| audio_only);
    // Every choice except audio-only joins two streams, which yt-dlp can't do without ffmpeg; converting needs it too.
    if selector.contains('+') || convert.is_some() {
        let ffmpeg = tokio::process::Command::new(&request.ffmpeg_bin)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if !ffmpeg.is_ok_and(|s| s.success()) {
            let task = if convert.is_some() { "convert audio" } else { "join video and audio" };
            return Err(format!(
                "ffmpeg is required to {task}. Use Install required tools in Settings. Tried “{}”.",
                request.ffmpeg_bin
            ));
        }
    }
    // yt-dlp skips a file that already exists instead of renaming, so it saves into a staging folder
    // and the finished file is moved out under a free name. The stable folder lets a paused download resume.
    let staging = partial_dir(request.id);
    let template = match request.file_name.as_deref().map(sanitize).filter(|n| !n.is_empty()) {
        Some(name) => format!("{}.%(ext)s", name.replace('%', "%%")),
        None => "%(title)s.%(ext)s".into(),
    };
    let mut cmd = tokio::process::Command::new(&request.ytdlp_bin);
    cmd.args(&options.extra_args)
        .args([
            "-f",
            selector,
            "-N",
            &request.fragments.max(1).to_string(),
            "--no-playlist",
            "--newline",
            "--progress",
            "--no-warnings",
            // `--print` implies quiet; keep yt-dlp's "[extractor] ..." lines for the log.
            "--no-quiet",
        ])
        .args([
            "--progress-template",
            "download:%(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s",
        ])
        .args(["--print", "after_move:filepath", "-o", &template, "-P"])
        .arg(&staging);
    // A bare command name is found on PATH by yt-dlp itself.
    if request.ffmpeg_bin.contains(std::path::is_separator) {
        cmd.arg("--ffmpeg-location").arg(&request.ffmpeg_bin);
    }
    if let Some(container) = options.container().filter(|_| !audio_only) {
        cmd.args(["--merge-output-format", container, "--remux-video", container]);
    }
    if let Some(format) = convert {
        // Best VBR quality; yt-dlp's default (5) is about 130 kbps for MP3.
        cmd.args(["-x", "--audio-format", format, "--audio-quality", "0"]);
    }
    if request.limit_bps > 0 {
        cmd.arg("-r").arg(request.limit_bps.to_string());
    }
    if let Some(proxy) = proxy()? {
        cmd.arg("--proxy").arg(proxy);
    }
    cmd.args(request.access.ytdlp_args(&request.url));
    let mut child = cmd
        .arg("--")
        .arg(&request.url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Couldn't run {}: {e}", request.ytdlp_bin))?;

    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr is piped")).lines();
    let read_out = async {
        let (mut base, mut last, mut path) = (0u64, 0u64, None);
        while let Ok(Some(line)) = stdout.next_line().await {
            match parse_progress(&line) {
                Some((done, total)) => {
                    // Video and audio download one after another, each counting from zero.
                    if done < last {
                        base += last;
                    }
                    last = done;
                    shared.received.store(base + done, Relaxed);
                    if let Some(total) = total {
                        shared.total.fetch_max(base + total, Relaxed);
                    }
                }
                None if line.starts_with('[') => shared.log(line),
                None if !line.trim().is_empty() => path = Some(PathBuf::from(line.trim())),
                None => {}
            }
        }
        path
    };
    let read_err = async {
        let mut last = None;
        while let Ok(Some(line)) = stderr.next_line().await {
            if !line.trim().is_empty() {
                // The last error becomes the result, which the app logs itself.
                if !line.starts_with("ERROR: ") {
                    shared.log(line.trim());
                }
                last = Some(line.trim().trim_start_matches("ERROR: ").to_string());
            }
        }
        last
    };
    let (path, last_err) = tokio::join!(read_out, read_err);
    let status = child.wait().await.map_err(err)?;
    match path {
        Some(path) if status.success() => {
            let dest = unique_path(&request.folder, &file_name_of(&path));
            move_file(&path, &dest).map_err(err)?;
            let _ = fs::remove_dir_all(&staging);
            Ok(dest)
        }
        _ => Err(last_err.unwrap_or_else(|| format!("yt-dlp exited with {status}"))),
    }
}

/// "1234 5678" from our progress template; yt-dlp writes "NA" for unknown values.
fn parse_progress(line: &str) -> Option<(u64, Option<u64>)> {
    let (done, total) = line.trim().split_once(' ')?;
    let done = done.parse::<f64>().ok()? as u64;
    Some((done, total.parse::<f64>().ok().map(|t| t as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "title": "Rust in 100 Seconds", "uploader": "Fireship", "duration": 151.0,
        "formats": [
            {"format_id": "sb0", "ext": "mhtml", "vcodec": "none", "acodec": "none"},
            {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 129.5, "filesize": 2400000},
            {"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 110.0, "filesize": 2100000},
            {"format_id": "18", "ext": "mp4", "height": 360, "fps": 30, "vcodec": "avc1", "acodec": "mp4a", "filesize": 9000000},
            {"format_id": "136", "ext": "mp4", "height": 720, "fps": 30, "vcodec": "avc1", "acodec": "none", "filesize_approx": 20000000},
            {"format_id": "299", "ext": "mp4", "height": 1080, "fps": 60, "vcodec": "avc1", "acodec": "none", "filesize": 50000000},
            {"format_id": "137", "ext": "mp4", "height": 1080, "fps": 30, "vcodec": "avc1", "acodec": "none", "filesize": 40000000},
            {"format_id": "248", "ext": "webm", "height": 1080, "fps": 30, "vcodec": "vp9", "acodec": "none", "filesize": 30000000}
        ]
    }"#;

    fn video(json: &str, prefs: &Options) -> VideoInfo {
        match parse(json, prefs).unwrap() {
            Page::Video(info) => info,
            Page::Playlist(_) => panic!("read as a playlist"),
        }
    }

    #[test]
    fn builds_choices_from_formats() {
        let info = video(SAMPLE, &Options::default());
        assert_eq!(info.title, "Rust in 100 Seconds");
        assert_eq!(info.duration_secs, Some(151));
        let labels: Vec<_> = info.options.iter().map(|o| o.label.to_string()).collect();
        assert_eq!(labels, ["Best quality", "1080p60", "720p", "360p", "Audio only"]);
        // Video-only streams add the best audio track; muxed ones don't.
        assert_eq!(info.options[1].size_bytes, Some(52_400_000));
        assert_eq!(info.options[3].size_bytes, Some(9_000_000));
        assert_eq!(info.options[4].selector, "ba[ext=m4a]/ba");
        // Pinned ids with mp4-compatible audio, so the saved file is the MP4 the label shows.
        assert_eq!(info.options[1].selector, "299+140/b[height=1080]");
        assert!(info.options[1].detail.starts_with("MP4"));
        assert_eq!(info.options[3].selector, "18/b[height=360]");
        assert_eq!(merged_ext("webm", "m4a"), "mkv");
        assert!(info.options[4].audio_only);
    }

    #[test]
    fn follows_codec_and_container() {
        let options = Options { codec: "vp9".into(), container: "mkv".into(), ..Default::default() };
        let info = video(SAMPLE, &options);
        // VP9 wins at 1080p over the 60 fps H.264 stream, and pairs with the webm audio.
        assert_eq!(info.options[1].label, "1080p");
        assert_eq!(info.options[1].selector, "248+251/b[height=1080]");
        assert!(info.options[1].detail.starts_with("MKV"));
        assert!(info.options.last().unwrap().detail.starts_with("M4A"));
        // Converted audio shows the type it's saved as.
        let info = video(SAMPLE, &Options { audio: "mp3".into(), ..Default::default() });
        assert!(info.options.last().unwrap().detail.starts_with("MP3"));
    }

    #[test]
    fn lists_playlist_videos() {
        // `--flat-playlist` output, trimmed; entries without a link are skipped.
        let json = r#"{
            "_type": "playlist", "title": "Popular Music Videos", "uploader": "Music",
            "entries": [
                {"_type": "url", "url": "https://www.youtube.com/watch?v=a", "title": "First"},
                {"_type": "url", "url": "b", "title": "No link"},
                {"_type": "url", "url": "https://www.youtube.com/watch?v=c"}
            ]
        }"#;
        let Page::Playlist(list) = parse(json, &Options::default()).unwrap() else { panic!("read as a video") };
        assert_eq!((list.title.as_ref(), list.uploader.as_deref()), ("Popular Music Videos", Some("Music")));
        let urls: Vec<_> = list.entries.iter().map(|(url, title)| (url.as_str(), title.as_ref())).collect();
        assert_eq!(
            urls,
            [
                ("https://www.youtube.com/watch?v=a", "First"),
                ("https://www.youtube.com/watch?v=c", "https://www.youtube.com/watch?v=c")
            ]
        );
        assert!(parse(r#"{"_type": "playlist", "title": "x", "entries": []}"#, &Options::default()).is_err());
        assert!(in_playlist("https://www.youtube.com/watch?v=a&list=RDa"));
        assert!(in_playlist("https://youtu.be/a?list=PL1"));
        assert!(!in_playlist("https://www.youtube.com/watch?v=a"));
        assert!(!in_playlist("https://vimeo.com/a?list=1"));
    }

    #[test]
    fn splits_extra_args() {
        assert_eq!(
            split_args(r#" --embed-metadata  --cookies-from-browser "chrome:Profile 1" -o '' "#),
            ["--embed-metadata", "--cookies-from-browser", "chrome:Profile 1", "-o", ""]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn rejects_bad_output() {
        assert!(parse("not json", &Options::default()).is_err());
        assert!(parse(r#"{"title": "x", "formats": []}"#, &Options::default()).is_err());
    }

    #[test]
    fn matches_hosts() {
        assert!(handles("https://www.youtube.com/watch?v=1"));
        assert!(handles("https://youtu.be/1"));
        assert!(!handles("https://notyoutube.com/a.zip"));
        assert!(!handles("https://example.com/youtube.com.zip"));
    }

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress("1024 4096"), Some((1024, Some(4096))));
        assert_eq!(parse_progress("1024 NA"), Some((1024, None)));
        assert_eq!(parse_progress("/Users/me/Downloads/Video.mp4"), None);
    }
}
