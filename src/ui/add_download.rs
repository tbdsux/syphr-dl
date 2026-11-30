use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    form::{Field, Form},
    h_flex,
    input::{Input, InputEvent, InputState},
    radio::{Radio, RadioGroup},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::download::{Download, Kind, Source, Status, format_bytes, format_duration};
use crate::engine::ytdlp::{self, Page, PlaylistInfo, VideoInfo};
use crate::engine::{self, LinkInfo};
use crate::links::is_web_link;
use crate::ui::settings::AppSettings;

enum Lookup {
    /// Nothing that looks like a link yet.
    NotNeeded,
    Loading,
    Ready(VideoInfo),
    Playlist(PlaylistInfo),
    File(LinkInfo),
    Failed(SharedString),
}

pub enum AddEvent {
    Submit,
    /// Add it to a queue without starting it.
    Later,
}

/// The title-bar link field's state; it renders the panel that drops down below the field.
pub struct AddDownload {
    url: Entity<InputState>,
    folder: Entity<InputState>,
    name: Entity<InputState>,
    /// The guess last put in `name`; a different value means the user typed their own.
    auto_name: String,
    /// Where the link field was last drawn, to tell a click on it from one outside the panel.
    pub field_bounds: Bounds<Pixels>,
    open: bool,
    /// Typing waits to open the panel; set until the wait ends or the user dismisses it.
    open_pending: bool,
    lookup: Lookup,
    choice: usize,
    /// The link whose whole playlist was asked for, rather than just its video.
    whole_playlist: Option<String>,
    _lookup_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AddDownload {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("Paste a link or YouTube URL to download"));
        let dir = AppSettings::get(cx).download_dir.clone();
        let folder = cx.new(|cx| InputState::new(window, cx).default_value(dir));
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe(&url, |this, _, event, cx| match event {
            InputEvent::Change => this.url_changed(cx),
            InputEvent::PressEnter { .. } => cx.emit(AddEvent::Submit),
            _ => {}
        });
        Self {
            url,
            folder,
            name,
            auto_name: String::new(),
            field_bounds: Bounds::default(),
            open: false,
            open_pending: false,
            lookup: Lookup::NotNeeded,
            choice: 0,
            whole_playlist: None,
            _lookup_task: None,
            _subscriptions: vec![subscription],
        }
    }

    pub fn url(&self) -> &Entity<InputState> {
        &self.url
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens only when there is a link to act on.
    pub fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let open = open && !self.url_text(cx).is_empty();
        self.open_pending = false;
        if self.open != open {
            self.open = open;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.url.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Clears the field after a download was added or the user cancelled.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url.update(cx, |state, cx| state.set_value("", window, cx));
        let dir = AppSettings::get(cx).download_dir.clone();
        self.folder.update(cx, |state, cx| state.set_value(dir, window, cx));
        self.name.update(cx, |state, cx| state.set_value("", window, cx));
        self.auto_name.clear();
        self.lookup = Lookup::NotNeeded;
        self._lookup_task = None;
        self.open = false;
        self.open_pending = false;
        cx.notify();
    }

    /// Fills the field with the copied link and opens the panel; false when the clipboard holds no link.
    pub fn paste_copied_link(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(link) = cx.read_from_clipboard().and_then(|item| item.text()).map(|t| t.trim().to_string()) else {
            return false;
        };
        if !is_web_link(&link) {
            return false;
        }
        self.fill(link, None, None, window, cx);
        true
    }

    /// Puts `link` in the field, with an optional folder and file name, and opens the panel.
    pub fn fill(
        &mut self,
        link: String,
        folder: Option<String>,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.url.update(cx, |state, cx| state.set_value(link, window, cx));
        if let Some(folder) = folder {
            self.folder.update(cx, |state, cx| state.set_value(folder, window, cx));
        }
        if let Some(name) = name {
            self.name.update(cx, |state, cx| state.set_value(name, window, cx));
        }
        self.url_changed(cx);
        self.set_open(true, cx);
    }

    fn url_text(&self, cx: &App) -> String {
        self.url.read(cx).value().trim().to_string()
    }

    fn url_changed(&mut self, cx: &mut Context<Self>) {
        let url = self.url_text(cx);
        // Replacing the task drops (cancels) any lookup for the previous text.
        self._lookup_task = None;
        let is_link = is_web_link(&url);
        // Right away, so Start can't submit the previous text's result during the wait.
        self.lookup = if is_link { Lookup::Loading } else { Lookup::NotNeeded };
        self.open_pending = !url.is_empty();
        if url.is_empty() {
            self.open = false;
        }
        cx.notify();
        if url.is_empty() {
            return;
        }
        let playlist = self.whole_playlist.as_deref() == Some(url.as_str());
        self._lookup_task = Some(cx.spawn(async move |this, cx| {
            // Let typing or a paste settle before opening the panel or starting a process or request.
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let Ok(ytdlp_path) = this.update(cx, |this, cx| {
                this.open |= std::mem::take(&mut this.open_pending);
                cx.notify();
                AppSettings::get(cx).ytdlp_path.clone()
            }) else {
                return;
            };
            if !is_link {
                return;
            }
            let result = if ytdlp::handles(&url) {
                let probe = async move { ytdlp::probe(&crate::tools::resolve(&ytdlp_path), &url, playlist) };
                cx.background_spawn(probe).await.map(|page| match page {
                    Page::Video(info) => Lookup::Ready(info),
                    Page::Playlist(list) => Lookup::Playlist(list),
                })
            } else {
                // reqwest needs the tokio runtime; the handle is awaited from here.
                match engine::RUNTIME.spawn(async move { engine::inspect(&url, &Default::default()).await }).await {
                    Ok(result) => result.map(Lookup::File),
                    Err(e) => Err(e.to_string()),
                }
            };
            this.update(cx, |this, cx| {
                this.choice = 0;
                this.lookup = result.unwrap_or_else(|message| Lookup::Failed(message.into()));
                cx.notify();
            })
            .ok();
        }));
    }

    /// Looks the link up again as its whole playlist, or as just its video.
    fn set_whole_playlist(&mut self, whole: bool, cx: &mut Context<Self>) {
        self.whole_playlist = whole.then(|| self.url_text(cx));
        self.url_changed(cx);
    }

    /// The downloads to add, numbered from `id` (several for a playlist), or an explanation of what's missing.
    pub fn request(&self, id: u64, cx: &App) -> Result<Vec<Download>, &'static str> {
        let url = self.url_text(cx);
        if !is_web_link(&url) {
            return Err("Enter a link that starts with http://, https:// or ftp://");
        }
        let folder: SharedString = self.folder.read(cx).value().trim().to_string().into();
        let typed = self.name.read(cx).value().trim().to_string();
        let file_name = (!typed.is_empty() && typed != self.auto_name).then_some(typed);
        let base = Download {
            id,
            name: "".into(),
            url: url.clone().into(),
            kind: kind_for(&url),
            source: Source::Direct,
            status: Status::Queued,
            total_bytes: None,
            received_bytes: 0,
            bytes_per_sec: 0,
            folder,
            format: None,
            selector: None,
            file_name: file_name.clone(),
            path: None,
            fragments: Vec::new(),
            speed_history: Vec::new(),
            limit_kbps: None,
            access: Default::default(),
            queue: crate::queue::MAIN,
            position: 0,
        };
        match &self.lookup {
            Lookup::NotNeeded => Err("Enter a link that starts with http://, https:// or ftp://"),
            Lookup::Loading => Err("Wait for the link to be checked."),
            Lookup::Failed(_) => Err("This link couldn't be checked. Fix the link and try again."),
            Lookup::File(info) => Ok(vec![Download {
                name: file_name.unwrap_or_else(|| info.name.clone()).into(),
                kind: kind_for(&info.name),
                total_bytes: info.total,
                ..base
            }]),
            Lookup::Ready(info) => {
                let option = &info.options[self.choice.min(info.options.len() - 1)];
                Ok(vec![Download {
                    name: file_name.map(Into::into).unwrap_or_else(|| info.title.clone()),
                    kind: if option.audio_only { Kind::Music } else { Kind::Video },
                    source: Source::YtDlp,
                    total_bytes: option.size_bytes,
                    format: Some(option.label.clone()),
                    selector: Some(option.selector.clone()),
                    ..base
                }])
            }
            // Each video is its own download, named after its title.
            Lookup::Playlist(list) => {
                let (label, selector) = ytdlp::PLAYLIST_FORMATS[self.choice.min(ytdlp::PLAYLIST_FORMATS.len() - 1)];
                let kind = if selector.starts_with("ba") { Kind::Music } else { Kind::Video };
                Ok(list
                    .entries
                    .iter()
                    .zip(id..)
                    .map(|((url, title), id)| Download {
                        id,
                        name: title.clone(),
                        url: url.clone().into(),
                        kind,
                        source: Source::YtDlp,
                        format: Some(label.into()),
                        selector: Some(selector.into()),
                        file_name: None,
                        ..base.clone()
                    })
                    .collect())
            }
        }
    }

    fn guessed_name(&self) -> String {
        match &self.lookup {
            Lookup::Ready(info) => info.title.to_string(),
            Lookup::File(info) => info.name.clone(),
            _ => String::new(),
        }
    }

    fn render_lookup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let muted = cx.theme().muted_foreground;
        Some(match &self.lookup {
            Lookup::NotNeeded => return None,
            Lookup::Loading => h_flex()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(Spinner::new().small())
                .child(if ytdlp::handles(&self.url_text(cx)) {
                    "Looking up available formats with yt-dlp…"
                } else {
                    "Checking the link…"
                })
                .into_any_element(),
            Lookup::Failed(message) => h_flex()
                .gap_2()
                .items_start()
                .text_sm()
                .child(Icon::new(IconName::CircleX).small().text_color(cx.theme().danger))
                .child(div().flex_1().min_w_0().child(message.clone()))
                .when(ytdlp::handles(&self.url_text(cx)), |this| {
                    this.children(crate::tools::install_button(cx).map(|b| b.small()))
                })
                .child(
                    Button::new("retry")
                        .small()
                        .outline()
                        .label("Try again")
                        .on_click(cx.listener(|this, _, _, cx| this.url_changed(cx))),
                )
                .into_any_element(),
            Lookup::Ready(info) => {
                let meta = [info.uploader.as_ref().map(|u| u.to_string()), info.duration_secs.map(format_duration)];
                let labels = info.options.iter().map(|o| format!("{} — {}", o.label, o.detail));
                self.render_choices(info.title.clone(), meta, labels, cx)
                    .when(ytdlp::in_playlist(&self.url_text(cx)), |this| {
                        this.child(
                            h_flex().child(
                                Button::new("whole-playlist")
                                    .small()
                                    .link()
                                    .label("Download the whole playlist instead")
                                    .on_click(cx.listener(|this, _, _, cx| this.set_whole_playlist(true, cx))),
                            ),
                        )
                    })
                    .into_any_element()
            }
            Lookup::Playlist(list) => {
                let count = match list.entries.len() {
                    1 => "1 video".to_string(),
                    n => format!("{n} videos"),
                };
                let meta = [Some(count), list.uploader.as_ref().map(|u| u.to_string())];
                let labels = ytdlp::PLAYLIST_FORMATS.iter().map(|(label, _)| label.to_string());
                self.render_choices(list.title.clone(), meta, labels, cx)
                    .when(self.whole_playlist.as_deref() == Some(self.url_text(cx).as_str()), |this| {
                        this.child(
                            h_flex().child(
                                Button::new("only-video")
                                    .small()
                                    .link()
                                    .label("Download only this video")
                                    .on_click(cx.listener(|this, _, _, cx| this.set_whole_playlist(false, cx))),
                            ),
                        )
                    })
                    .into_any_element()
            }
            Lookup::File(info) => {
                let ext = std::path::Path::new(&info.name).extension().map(|e| e.to_string_lossy().to_uppercase());
                let size = info.total.map(format_bytes).unwrap_or_else(|| "Size unknown".into());
                let mime = info.content_type.as_deref().and_then(|t| t.split(';').next()).map(|t| t.trim().to_string());
                let meta = [ext, Some(size), mime].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                v_flex()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).line_clamp(2).child(info.name.clone()))
                    .child(div().text_xs().text_color(muted).child(meta))
                    .when(!info.ranged, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Downloads in one part; can't resume after a pause."),
                        )
                    })
                    .into_any_element()
            }
        })
    }

    /// The title, a line of details, and the format choices.
    fn render_choices(
        &self,
        title: SharedString,
        meta: [Option<String>; 2],
        labels: impl Iterator<Item = String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let meta = meta.into_iter().flatten().collect::<Vec<_>>().join(" · ");
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).line_clamp(2).child(title))
                    .when(!meta.is_empty(), |this| {
                        this.child(div().text_xs().text_color(cx.theme().muted_foreground).child(meta))
                    }),
            )
            .child(
                RadioGroup::vertical("format")
                    .selected_index(Some(self.choice))
                    // By index: "Best quality" repeats the top option's selector, so selectors aren't unique ids.
                    .children(labels.enumerate().map(|(ix, label)| Radio::new(("format", ix)).label(label)))
                    .on_change(cx.listener(|this, ix: &usize, _, cx| {
                        this.choice = *ix;
                        cx.notify();
                    })),
            )
    }
}

/// A download for a link added without the panel: no lookup, so name and size come once it starts.
/// Video sites get yt-dlp's best quality.
pub fn unchecked_download(id: u64, url: &str, folder: &str, file_name: Option<String>, status: Status) -> Download {
    let media = ytdlp::handles(url);
    let path = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    // A video page's path says nothing; its title replaces the link once downloaded.
    let guess = match path.rsplit('/').next() {
        Some(name) if !media && !name.is_empty() && path.matches('/').count() > 2 => name,
        _ => url,
    };
    Download {
        id,
        name: file_name.clone().unwrap_or_else(|| guess.to_string()).into(),
        url: url.to_string().into(),
        kind: if media { Kind::Video } else { kind_for(url) },
        source: if media { Source::YtDlp } else { Source::Direct },
        status,
        total_bytes: None,
        received_bytes: 0,
        bytes_per_sec: 0,
        folder: folder.to_string().into(),
        format: media.then(|| "Best quality".into()),
        selector: media.then(|| "bv*+ba/b".into()),
        file_name,
        path: None,
        fragments: Vec::new(),
        speed_history: Vec::new(),
        limit_kbps: None,
        access: Default::default(),
        queue: crate::queue::MAIN,
        position: 0,
    }
}

pub fn kind_for(url: &str) -> Kind {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" => Kind::Video,
        "mp3" | "m4a" | "flac" | "wav" | "ogg" => Kind::Music,
        "zip" | "rar" | "7z" | "tar" | "gz" => Kind::Archive,
        "exe" | "msi" | "dmg" | "pkg" | "deb" | "iso" | "appimage" => Kind::Program,
        _ => Kind::Document,
    }
}

impl EventEmitter<AddEvent> for AddDownload {}

impl Render for AddDownload {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the name field showing the latest guess until the user types over it.
        let guess = self.guessed_name();
        if guess != self.auto_name {
            if self.name.read(cx).value().trim() == self.auto_name {
                self.name.update(cx, |state, cx| state.set_value(guess.clone(), window, cx));
            }
            self.auto_name = guess;
        }
        let url = self.url_text(cx);
        // Name, folder and Start appear only once the link checked out.
        let ready = matches!(self.lookup, Lookup::Ready(_) | Lookup::Playlist(_) | Lookup::File(_));
        // A playlist's videos are named after their titles.
        let playlist = matches!(self.lookup, Lookup::Playlist(_));
        let label = if matches!(self.lookup, Lookup::File(_)) { "File" } else { "Format" };
        let hint = (!is_web_link(&url)).then_some("Links start with http://, https:// or ftp://");
        let lookup = self.render_lookup(cx);
        v_flex()
            .w(rems(34.))
            .gap_3()
            .when_some(hint, |this, hint| {
                this.child(div().text_xs().text_color(cx.theme().muted_foreground).child(hint))
            })
            .child(
                Form::new()
                    .when_some(lookup, |this, lookup| this.child(Field::new().label(label).child(lookup)))
                    .when(ready && !playlist, |this| {
                        this.child(
                            Field::new()
                                .label("File name")
                                .child(Input::new(&self.name).small().prefix(IconName::File)),
                        )
                    })
                    .when(ready, |this| {
                        this.child(
                            Field::new()
                                .label("Save to")
                                .child(Input::new(&self.folder).small().prefix(IconName::Folder)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-add")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    )
                    .child(
                        Button::new("later")
                            .small()
                            .outline()
                            .label("Download later")
                            .tooltip("Adds it to the queue on screen, or Main, without starting it")
                            .disabled(!ready)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AddEvent::Later))),
                    )
                    .child(
                        Button::new("start")
                            .small()
                            .primary()
                            .label("Start download")
                            .disabled(!ready)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AddEvent::Submit))),
                    ),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.set_open(false, cx);
                    window.blur(cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, Status, is_web_link, kind_for, unchecked_download};

    #[test]
    fn link_checks() {
        assert!(is_web_link("https://a.com/x.zip"));
        assert!(!is_web_link("https://"));
        assert!(is_web_link("ftp://a.com/x"));
        assert!(!is_web_link("ftp://"));
        assert!(!is_web_link("file:///x"));
        assert_eq!(kind_for("https://a.com/setup.dmg?token=1"), Kind::Program);
        assert_eq!(kind_for("https://a.com/song.MP3"), Kind::Music);
        let d = unchecked_download(1, "https://a.com/files/x.zip?t=1", "~/D", None, Status::Queued);
        assert_eq!((d.name.as_ref(), d.kind, d.selector), ("x.zip", Kind::Archive, None));
        let d = unchecked_download(2, "https://www.youtube.com/watch?v=x", "~/D", None, Status::Paused);
        assert_eq!((d.kind, d.selector.as_deref()), (Kind::Video, Some("bv*+ba/b")));
        assert_eq!(
            unchecked_download(3, "https://a.com/", "~/D", None, Status::Queued).name.as_ref(),
            "https://a.com/"
        );
    }
}
