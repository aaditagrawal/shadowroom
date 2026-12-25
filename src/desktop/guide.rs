//! Offline, keyboard-accessible reader. Practice owns only six sample
//! decisions. No library ID, path or workspace action enters the exercise.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Launch {
    First,
    Updated,
    Unchanged,
}

fn version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.split('.');
    let result = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(result)
}

fn launch(
    previous: Option<&str>,
    current: &str,
    existing_profile: impl FnOnce() -> bool,
) -> Launch {
    match previous {
        Some(previous)
            if version(previous)
                .zip(version(current))
                .is_some_and(|(a, b)| a < b) =>
        {
            Launch::Updated
        }
        Some(_) => Launch::Unchanged,
        None if existing_profile() => Launch::Updated,
        None => Launch::First,
    }
}

pub(super) fn record_launch(settings: &mut Settings, data: &Path) -> Launch {
    const KEY: &str = "last_started_version";
    const CURRENT: &str = env!("CARGO_PKG_VERSION");
    let status = launch(
        settings.extra.get(KEY).and_then(Value::as_str),
        CURRENT,
        || {
            data.join(shadowroom::service::CATALOG_FILE).is_file()
                && shadowroom::settings::settings_path().is_ok_and(|p| p.is_file())
        },
    );
    if status != Launch::Unchanged {
        settings.extra.insert(KEY.into(), json!(CURRENT));
    }
    status
}

const UPDATES: &str = "What's new";
const CHAPTERS: [(&str, &str); 7] = [
    ("First shoot", include_str!("../../docs/guide/README.md")),
    ("Installation", include_str!("../../docs/guide/install.md")),
    ("Import", include_str!("../../docs/guide/import.md")),
    (
        "Review & export",
        include_str!("../../docs/guide/review.md"),
    ),
    ("Duplicates", include_str!("../../docs/guide/duplicates.md")),
    (
        "Troubleshooting",
        include_str!("../../docs/guide/troubleshooting.md"),
    ),
    (UPDATES, include_str!("../../docs/guide/updates.md")),
];

const NAMES: [&str; 6] = ["Alpine", "Lakeside", "Forest", "Boat", "Meadow", "Ridge"];

struct Topic {
    chapter: &'static str,
    title: &'static str,
    body: Vec<Block>,
    search: String,
}

enum Block {
    Text(String),
    Lead(String, String),
    Snippet(String),
    Photo(&'static str, &'static str),
}

// Keep the short Markdown subset in docs/guide readable even for --nodocs
// installs. Render link labels, never remote content or embedded HTML.
fn prose(s: &str) -> String {
    let mut text = s.replace("**", "").replace('`', "");
    while let Some(pos) = text.find("](") {
        let Some(start) = text[..pos].rfind('[') else {
            break;
        };
        let Some(len) = text[pos..].find(')') else {
            break;
        };
        text.replace_range(pos..=pos + len, "");
        text.remove(start);
    }
    text
}

fn topics() -> Vec<Topic> {
    let mut out = vec![Topic {
        chapter: "First shoot",
        title: "Practice with six photos",
        body: vec![],
        search: "try practice picks keyboard rating flag stars sample undo tutorial cull shortcut"
            .into(),
    }];
    for (chapter, md) in CHAPTERS {
        let mut code = false;
        for line in md.lines() {
            if line.starts_with("```") {
                code = !code;
                continue;
            }
            if line.starts_with('#') {
                let title = line.trim_start_matches('#').trim();
                out.push(Topic {
                    chapter,
                    title,
                    body: vec![],
                    search: format!("{chapter} {title}").to_lowercase(),
                });
                continue;
            }
            // Navigation is in the topic list. Keep the instructions themselves.
            if line.is_empty() || line.starts_with('[') || line.starts_with("| ---") {
                continue;
            }
            let topic = out.last_mut().unwrap();
            let block = if let Some((alt, filename)) = line
                .strip_prefix("![")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once("](images/"))
            {
                Block::Photo(filename, alt)
            } else if code {
                topic.search.push_str(&format!(" {}", line.to_lowercase()));
                Block::Snippet(line.into())
            } else {
                let text = if line.starts_with('|') {
                    line.trim_matches('|')
                        .split('|')
                        .map(|s| prose(s.trim()))
                        .collect::<Vec<_>>()
                        .join("   ·   ")
                } else {
                    prose(line)
                };
                topic.search.push(' ');
                topic.search.push_str(&text.to_lowercase());
                if let Some((heading, body)) = line
                    .strip_prefix("**")
                    .and_then(|s| s.split_once("** "))
                    .filter(|(h, _)| h.ends_with(['.', '?', '!']))
                {
                    Block::Lead(prose(heading), prose(body))
                } else {
                    Block::Text(text)
                }
            };
            topic.body.push(block);
        }
    }
    out.retain(|t| !t.body.is_empty() || t.title == "Practice with six photos");
    out
}

#[derive(Default, Clone, Copy)]
struct Practice {
    cursor: usize,
    flags: [i8; 6],
    stars: [u8; 6],
}

impl Practice {
    fn key(&mut self, key: &str) -> bool {
        let i = self.cursor;
        match key {
            "left" => self.cursor = i.saturating_sub(1),
            "right" => self.cursor = (i + 1).min(NAMES.len() - 1),
            "p" => self.flags[i] = 1,
            "x" => self.flags[i] = -1,
            "u" => self.flags[i] = 0,
            "r" => {
                self.stars[i] = 0;
                self.flags[i] = 0;
            }
            "0" | "1" | "2" | "3" | "4" | "5" => self.stars[i] = key.as_bytes()[0] - b'0',
            _ => return false,
        }
        true
    }
    fn picks(&self) -> usize {
        self.flags.iter().filter(|flag| **flag == 1).count()
    }
}

pub(super) struct Reader {
    pages: Vec<Topic>,
    article: usize,
    query: String,
    typing: bool,
    edit: text_input::Edit,
    matches: Vec<usize>,
    nav: ScrollHandle,
    body: ScrollHandle,
    assets: Option<PathBuf>,
    offline: Option<PathBuf>,
    demo: Practice,
    history: Vec<Practice>,
    enlarged: Option<&'static str>,
}

fn installed_guide(exe: &Path) -> Option<PathBuf> {
    let base = exe.parent()?.parent()?;
    let folder = if cfg!(target_os = "macos") {
        base.join("Resources/docs/guide")
    } else {
        base.join("share/doc/shadowroom/docs/guide")
    };
    // A checkout is only a development fallback. Never look for documents
    // in the current directory or inside a user's photo folders.
    if folder.join("images/import.png").is_file() {
        return Some(folder);
    }
    #[cfg(debug_assertions)]
    {
        let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/guide");
        if dev.join("images/import.png").is_file() {
            return Some(dev);
        }
    }
    None
}

impl Default for Reader {
    fn default() -> Self {
        let pages = topics();
        let assets = std::env::current_exe()
            .ok()
            .and_then(|p| installed_guide(&p));
        let offline = assets
            .as_ref()
            .map(|p| p.join("index.html"))
            .filter(|p| p.is_file());
        Self {
            matches: (0..pages.len()).collect(),
            pages,
            article: 0,
            query: String::new(),
            typing: false,
            edit: Default::default(),
            nav: ScrollHandle::new(),
            body: ScrollHandle::new(),
            assets,
            offline,
            demo: Practice::default(),
            history: vec![],
            enlarged: None,
        }
    }
}

impl Reader {
    pub(super) fn whats_new() -> Box<Self> {
        let mut reader = Box::<Self>::default();
        if let Some(index) = reader
            .pages
            .iter()
            .position(|topic| topic.chapter == UPDATES)
        {
            // Keep practice at zero. Lead the list with the version history
            // when entering through What's New, with the newest release first.
            reader.pages[1..].rotate_left(index - 1);
            reader.article = 1;
        }
        reader
    }
    pub(super) fn focused_edit(&mut self) -> Option<&mut text_input::Edit> {
        self.typing.then_some(&mut self.edit)
    }
    pub(super) fn status(&self) -> Value {
        json!({"topic":self.pages[self.article].title, "matches":self.matches.len(), "searching":self.typing, "enlarged":self.enlarged.is_some(), "sample":self.demo.cursor+1, "sample_picks":self.demo.picks(),"sample_stars":self.demo.stars[self.demo.cursor]})
    }
    fn jump(&mut self, index: usize) {
        self.article = index;
        self.enlarged = None;
        self.body.set_offset(point(px(0.), px(0.)));
        if let Some(i) = self.matches.iter().position(|&v| v == index) {
            self.nav.scroll_to_item(i);
        }
    }
    fn step(&mut self, offset: isize) {
        if let Some(i) = self.matches.iter().position(|&v| v == self.article)
            && let Some(&index) = self.matches.get(i.saturating_add_signed(offset))
        {
            self.jump(index)
        }
    }
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let terms = query.split_whitespace().take(12).collect::<Vec<_>>();
        self.matches = (0..self.pages.len())
            .filter(|&i| terms.iter().all(|term| self.pages[i].search.contains(term)))
            .collect();
        if !terms.is_empty() {
            self.matches.sort_by_key(|&i| {
                let title = self.pages[i].title.to_lowercase();
                std::cmp::Reverse(terms.iter().filter(|&&term| title.contains(term)).count())
            });
            if let Some(&first) = self.matches.first() {
                self.jump(first);
            }
        }
        self.nav.set_offset(point(px(0.), px(0.)));
    }
    fn clear(&mut self) {
        self.typing = false;
        self.query.clear();
        self.filter();
        self.nav.scroll_to_top_of_item(self.article);
    }
    fn practice(&mut self, key: &str) {
        let last = self.demo;
        if key == "undo" {
            if let Some(last) = self.history.pop() {
                self.demo = last;
            }
        } else if key == "reset" {
            self.demo = Practice::default();
            self.history.clear();
        } else if self.demo.key(key)
            && (last.flags != self.demo.flags || last.stars != self.demo.stars)
        {
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(last);
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Topic(usize),
    Find,
    Clear,
    Step(isize),
    Sample(usize),
    Key(&'static str),
    Enlarge(&'static str),
    Fit,
    OpenOffline,
}
impl Workspace {
    fn guide_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(g) = &mut self.user_guide else {
            return;
        };
        g.typing = false;
        match action {
            Action::Topic(index) => g.jump(index),
            Action::Find => {
                g.typing = true;
                g.edit.select_all(&g.query);
            }
            Action::Clear => g.clear(),
            Action::Step(step) => g.step(step),
            Action::Sample(i) => g.demo.cursor = i,
            Action::Key(key) => g.practice(key),
            Action::Enlarge(name) => g.enlarged = Some(name),
            Action::Fit => g.enlarged = None,
            Action::OpenOffline => {
                if let Some(index) = &g.offline {
                    cx.open_with_system(index);
                }
            }
        }
        cx.notify();
    }

    /// Keep text editing and exercise keys entirely inside the reader.
    /// The workspace has already handled quit and the command palette.
    pub(super) fn guide_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(g) = self.user_guide.as_mut() else {
            return false;
        };
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let primary = mods.control || mods.platform;
        if g.enlarged.is_some() {
            if matches!(key, "escape" | "enter" | "space" | "z") {
                g.enlarged = None;
            }
        } else if (primary && key == "f") || (!g.typing && key == "/") {
            g.typing = true;
            g.edit.select_all(&g.query);
        } else if key == "escape" {
            if !g.typing && g.query.is_empty() {
                return false;
            }
            g.clear();
        } else if matches!(key, "up" | "down" | "tab") {
            g.step(if key == "up" || key == "tab" && mods.shift {
                -1
            } else {
                1
            });
        } else if g.typing {
            if key == "enter" && !g.matches.is_empty() {
                g.typing = false;
            } else if g.edit.key(&mut g.query, event, cx) {
                g.filter();
            }
        } else if !g.matches.is_empty() {
            match key {
                "pageup" | "pagedown" | "space" | "home" | "end" => {
                    let top = -f32::from(g.body.offset().y);
                    let height = f32::from(g.body.bounds().size.height);
                    let max = f32::from(g.body.max_offset().height).max(0.);
                    let next = match key {
                        "home" => 0.,
                        "end" => max,
                        "pageup" => top - height * 0.9,
                        "space" if mods.shift => top - height * 0.9,
                        _ => top + height * 0.9,
                    };
                    g.body.set_offset(point(px(0.), px(-next.clamp(0., max))));
                }
                "z" if primary && g.article == 0 => g.practice("undo"),
                _ if primary || mods.alt => {}
                _ if g.article == 0 => g.practice(key),
                "left" => g.step(-1),
                "right" => g.step(1),
                _ => {}
            }
        }
        cx.notify();
        true
    }

    fn guide_button(
        &self,
        id: impl Into<ElementId>,
        label: &str,
        action: Action,
        primary: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.dialog_button(
            id,
            label,
            if primary {
                ButtonKind::Primary
            } else {
                ButtonKind::Secondary
            },
            false,
        )
        .on_click(cx.listener(move |this, _, _, cx| this.guide_action(action, cx)))
    }

    /// The six photographs are crops of our own unmodified Import capture.
    /// All instances share the same GPUI image resource.
    fn practice_view(&self, g: &Reader, width: f32, cx: &Context<Self>) -> AnyElement {
        let demo = g.demo;
        let mut sheet = div().flex().flex_wrap().gap(px(space::SM)).flex_shrink_0();
        let w = ((width - 2. * space::SM) / 3.).floor().clamp(72., 196.);
        let ratio = w / 186.;
        let h = (120. * ratio).round();
        let hover = self.hover_bg();
        for (i, name) in NAMES.iter().enumerate() {
            let x = 433. + 196. * (i % 3) as f32;
            let y = 144. + 184. * (i / 3) as f32;
            let selected = demo.cursor == i;
            let label = match demo.flags[i] {
                1 => "Pick",
                -1 => "Reject",
                _ => "",
            };
            let color = match demo.flags[i] {
                1 => self.pick_color(),
                -1 => self.reject_color(),
                _ => self.muted(),
            };
            let stars = "★".repeat(demo.stars[i] as usize);
            let mut photo = div()
                .relative()
                .w(px(w))
                .h(px(h))
                .overflow_hidden()
                .bg(self.canvas_bg());
            if let Some(root) = &g.assets {
                photo = photo.child(
                    img(root.join("images/import.png"))
                        .absolute()
                        .w(px(1344. * ratio))
                        .h(px(840. * ratio))
                        .left(px(-x * ratio))
                        .top(px(-y * ratio)),
                );
            } else {
                photo = photo.flex().items_center().justify_center().child(*name);
            }
            sheet = sheet.child(
                div()
                    .id(("guide-sample", i))
                    .w(px(w))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .when(selected, |s| s.bg(self.selected_bg()))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.guide_action(Action::Sample(i), cx)),
                    )
                    .child(
                        photo.child(div().absolute().inset_0().border_2().border_color(
                            if selected {
                                self.accent()
                            } else {
                                transparent_black()
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .px(px(space::XS))
                            .py(px(space::XS))
                            .gap(px(space::XS))
                            .items_center()
                            .text_size(ui::font(ui::text::LABEL))
                            .child(format!("{}", 2101 + i))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_color(color)
                                    .child(label),
                            )
                            .child(div().text_color(self.muted()).child(stars)),
                    ),
            );
        }
        let count = demo.picks();
        let tip = if count == 2 {
            "Two picks ready. In Catalog, Export 2 picks… copies both photos."
        } else {
            "Choose two picks. Stars alone don't add a photo to the export."
        };
        let mut buttons = div().flex().flex_wrap().gap(px(space::SM));
        for (i, (key, label)) in [
            ("p", "Pick  P"),
            ("x", "Reject  X"),
            ("u", "Clear  U"),
            ("5", "5 stars"),
            ("undo", "Undo"),
            ("reset", "Start over"),
        ]
        .into_iter()
        .enumerate()
        {
            buttons = buttons.child(self.guide_button(
                ("guide-practice", i),
                label,
                Action::Key(key),
                key == "p",
                cx,
            ));
        }
        div().flex().flex_col().flex_shrink_0().gap(px(space::MD))
            .child("Select a photo or use ← and →. Press P to pick, X to reject, U to clear the flag and 1–5 to rate.")
            .child(sheet)
            .child(buttons)
            .child(div().font_weight(FontWeight::MEDIUM).child(format!("{} of 6 picked   ·   IMG_{}.JPG   ·   {} {}",count,demo.cursor+2101,demo.stars[demo.cursor], if demo.stars[demo.cursor] == 1 { "star" } else { "stars" })))
            .child(tip)
            .child(div().text_color(self.muted()).child("Practice only. Your library stays untouched. Close the guide to reset these samples."))
            .into_any_element()
    }
    pub(super) fn guide_view(&self, g: &Reader, cx: &Context<Self>) -> AnyElement {
        let width = (self.workspace_size.0 - 2. * space::LG)
            .min(1024. * ui::text_scale().max(1.))
            .max(280.);
        let height = (self.workspace_size.1 - 2. * space::LG).clamp(230., 780.);
        let side = (width * 0.29).clamp(180., 280.);
        let compact = width < 680.;
        let updated = g.pages[g.article].chapter == UPDATES && g.query.is_empty();
        let header = self.modal_header(
            if updated { "What's New" } else { "User Guide" },
            Some(("close-reader", Cmd::Close)),
            cx,
        );
        let mut dialog = self
            .modal_surface("offline-reader", 1024.)
            .h(px(height))
            .child(header);
        let hover = self.hover_bg();
        if let Some((file, root)) = g.enlarged.zip(g.assets.as_ref()) {
            dialog = dialog
                .child(
                    div()
                        .id("guide-full")
                        .flex_1()
                        .min_h(px(0.))
                        .cursor_pointer()
                        .bg(self.canvas_bg())
                        .child(
                            img(root.join("images").join(file))
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.guide_action(Action::Fit, cx))),
                )
                .child(
                    self.modal_footer()
                        .child("Click the image or press Esc to return")
                        .child(self.guide_button("guide-fit", "Back", Action::Fit, true, cx)),
                );
        } else {
            let mut search = div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(space::SM))
                .px(px(space::MD))
                .py(px(space::SM))
                .child(
                    div()
                        .id("guide-search")
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .h(px(ui::CONTROL_HEIGHT))
                        .bg(self.bg())
                        .flex()
                        .items_center()
                        .gap(px(space::SM))
                        .px(px(space::SM))
                        .border_1()
                        .border_color(if g.typing {
                            self.accent()
                        } else {
                            self.border()
                        })
                        .cursor(CursorStyle::IBeam)
                        .on_click(cx.listener(|this, _, _, cx| this.guide_action(Action::Find, cx)))
                        .child(icon("search", self.icon_muted()))
                        .child(div().flex_1().min_w(px(0.)).overflow_hidden().child(
                            self.input_field(
                                &g.edit,
                                &g.query,
                                "Search the guide…",
                                g.typing,
                                g.typing,
                            ),
                        ))
                        .when(!g.typing, |s| s.child(self.keycaps("⌘F"))),
                );
            if g.typing || !g.query.is_empty() {
                search = search.child(self.guide_button(
                    "guide-clear",
                    "Clear",
                    Action::Clear,
                    false,
                    cx,
                ));
            }
            if !compact {
                search = search.child(self.button(
                    "guide-quick",
                    "Quick Keys",
                    "files",
                    Cmd::GettingStarted,
                    false,
                    cx,
                ));
            }
            let mut nav = div()
                .id("guide-topics")
                .track_scroll(&g.nav)
                .overflow_y_scroll()
                .size_full()
                .flex()
                .flex_col();
            let mut previous = None;
            for &i in &g.matches {
                let t = &g.pages[i];
                let heading = previous != Some(t.chapter);
                previous = Some(t.chapter);
                nav = nav.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .when(heading, |s| {
                            s.child(
                                div()
                                    .pt(px(space::MD))
                                    .pb(px(space::XS))
                                    .px(px(space::MD))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(ui::font(ui::text::LABEL))
                                    .text_color(self.muted())
                                    .child(t.chapter),
                            )
                        })
                        .child(
                            div()
                                .id(("guide-index", i))
                                .px(px(space::MD))
                                .py(px(space::SM))
                                .cursor_pointer()
                                .border_l_2()
                                .border_color(if i == g.article {
                                    self.accent()
                                } else {
                                    transparent_black()
                                })
                                .when(i == g.article, |s| {
                                    s.bg(self.selected_bg()).font_weight(FontWeight::MEDIUM)
                                })
                                .when(i != g.article, |s| s.hover(move |s| s.bg(hover)))
                                .child(t.title)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.guide_action(Action::Topic(i), cx)
                                })),
                        ),
                );
            }
            let nav = div()
                .bg(self.panel())
                .flex_shrink_0()
                .when(compact, |s| s.w_full().h(px(height * 0.22)))
                .when(!compact, |s| s.w(px(side)).h_full())
                .child(self.scrollable("guide-index-bar", &g.nav, nav.into_any_element(), cx));
            let readable =
                (width - if compact { 0. } else { side } - 2. * space::LG - 14.).max(160.);
            let mut article = div()
                .id("guide-article")
                .track_scroll(&g.body)
                .overflow_y_scroll()
                .size_full()
                .p(px(space::LG))
                .flex()
                .flex_col()
                .gap(px(space::MD))
                .text_size(ui::font(ui::text::TITLE))
                .line_height(px(ui::scaled(20.)));
            let topic = &g.pages[g.article];
            if g.matches.is_empty() {
                article = article.child(
                    "No matching topic. Try a command, a filename extension or a shorter search.",
                );
            } else {
                article = article.child(
                    div()
                        .flex_shrink_0()
                        .text_size(ui::font(ui::text::DISPLAY))
                        .font_weight(FontWeight::MEDIUM)
                        .child(topic.title),
                );
                if g.article == 0 {
                    article = article.child(self.practice_view(g, readable, cx));
                }
                for (i, block) in topic.body.iter().enumerate() {
                    let row = div().flex_shrink_0();
                    article = article.child(match block {
                        Block::Text(text) => row.child(text.clone()),
                        Block::Lead(heading, text) => row
                            .flex()
                            .flex_col()
                            .gap(px(space::XS))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(heading.clone()),
                            )
                            .child(div().child(text.clone())),
                        Block::Snippet(s) => {
                            let text = s.clone();
                            row.bg(self.bg())
                                .p(px(space::SM))
                                .flex()
                                .flex_wrap()
                                .gap(px(space::SM))
                                .items_center()
                                .child(div().flex_1().min_w(px(0.)).child(s.clone()))
                                .child(
                                    self.dialog_button(
                                        ("copy-snippet", i),
                                        "Copy",
                                        ButtonKind::Secondary,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                text.clone(),
                                            ));
                                            this.announce("Command copied", Tone::Info);
                                            cx.notify();
                                        },
                                    )),
                                )
                        }
                        Block::Photo(file, alt) => {
                            let name = *file;
                            if let Some(root) = &g.assets {
                                row.child(
                                    div()
                                        .id(("guide-photo", i))
                                        .w_full()
                                        .h(px(readable * 0.625))
                                        .cursor_pointer()
                                        .child(
                                            img(root.join("images").join(file))
                                                .size_full()
                                                .object_fit(ObjectFit::Contain),
                                        )
                                        .tooltip(self.tip("Enlarge screenshot", ""))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.guide_action(Action::Enlarge(name), cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .pt(px(space::XS))
                                        .text_color(self.muted())
                                        .text_size(ui::font(ui::text::LABEL))
                                        .child(*alt),
                                )
                            } else {
                                row
                            }
                        }
                    });
                }
            }
            let body = div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .child(self.scrollable(
                    "guide-article-bar",
                    &g.body,
                    article.into_any_element(),
                    cx,
                ));
            let pos = g
                .matches
                .iter()
                .position(|v| *v == g.article)
                .map_or(0, |p| p + 1);
            let mut buttons = div().flex().items_center().gap(px(space::SM));
            if updated {
                if !compact {
                    buttons = buttons.child(self.guide_button(
                        "guide-try-practice",
                        "Try the Sample Shoot",
                        Action::Topic(0),
                        false,
                        cx,
                    ));
                }
                buttons = buttons.child(self.action_button(
                    "guide-done",
                    "Done",
                    Cmd::Close,
                    ButtonKind::Primary,
                    false,
                    cx,
                ));
            } else if pos > 1 {
                buttons = buttons.child(self.guide_button(
                    "guide-previous",
                    "Previous",
                    Action::Step(-1),
                    false,
                    cx,
                ));
            }
            if !updated && pos < g.matches.len() {
                buttons = buttons.child(self.guide_button(
                    "guide-next",
                    "Next",
                    Action::Step(1),
                    true,
                    cx,
                ));
            }
            let mut left = div()
                .flex()
                .items_center()
                .gap(px(space::MD))
                .child(format!("{} / {}", pos, g.matches.len()));
            if !compact && g.offline.is_some() {
                left = left.child(
                    self.guide_button(
                        "guide-offline",
                        "Open in Browser",
                        Action::OpenOffline,
                        false,
                        cx,
                    )
                    .tooltip(self.tip("Open the local interactive guide", "")),
                );
            }
            dialog = dialog
                .child(search)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .min_h(px(0.))
                        .when(compact, |s| s.flex_col())
                        .child(nav)
                        .child(body),
                )
                .child(self.modal_footer().child(left).child(buttons));
        }
        self.modal_scrim(Overlay::GettingStarted)
            .p(px(space::LG))
            .child(dialog)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, CHAPTERS, Launch, Reader, launch};

    /// Good test: caught a version bump without its release notes.
    #[test]
    fn release_notes_open_once_on_upgrade_and_never_on_a_downgrade() {
        assert_eq!(launch(None, "0.2.10", || false), Launch::First);
        assert_eq!(launch(None, "0.2.10", || true), Launch::Updated);
        for (previous, expected) in [
            ("0.2.9", Launch::Updated),
            ("0.1.99", Launch::Updated),
            ("0.2.10", Launch::Unchanged),
            ("0.2.100", Launch::Unchanged),
            ("1.0.0", Launch::Unchanged),
            ("dev", Launch::Unchanged),
        ] {
            assert_eq!(launch(Some(previous), "0.2.10", || panic!()), expected);
        }
        let guide = Reader::whats_new();
        assert_eq!(
            guide.pages[guide.article].title,
            concat!("Shadowroom ", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn bundled_guide_search_and_navigation_do_not_need_images() {
        let mut g = Reader {
            assets: None,
            offline: None,
            ..Reader::default()
        };
        assert!(g.pages.len() >= 40);
        for (chapter, _) in CHAPTERS {
            assert!(g.pages.iter().any(|t| t.chapter == chapter));
        }
        for t in &g.pages {
            assert!(!t.title.is_empty());
            for b in &t.body {
                if let Block::Text(txt) = b {
                    assert!(
                        !txt.contains("](") && !txt.contains("**") && !txt.contains('`'),
                        "{txt}"
                    );
                }
            }
        }
        g.query = "DUPLICATE folder".into();
        g.filter();
        assert!(!g.matches.is_empty());
        assert!(g.pages[g.article].search.contains("duplicate"));
        g.query = "xyno-match".into();
        g.filter();
        assert!(g.matches.is_empty());
        g.step(1);
        g.clear();
        assert_eq!(g.matches.len(), g.pages.len());
        assert!(g.query.is_empty());
        g.jump(0);
        g.step(-1);
        assert_eq!(g.article, 0);
        g.step(1);
        assert_eq!(g.article, 1);
    }

    #[test]
    fn practice_is_isolated_bounded_and_reversible() {
        let mut g = Reader::default();
        for key in ["left", "p", "5", "right", "x", "p", "p"] {
            g.practice(key);
        }
        assert_eq!(g.demo.picks(), 2);
        assert_eq!(g.demo.stars[0], 5);
        g.practice("undo");
        assert_eq!(g.demo.flags, [1, -1, 0, 0, 0, 0]);
        for _ in 0..100 {
            g.practice("right");
            g.practice("5");
            g.practice("0");
        }
        assert_eq!(g.demo.cursor, 5);
        assert_eq!(g.history.len(), 64);
        g.practice("reset");
        g.practice("undo");
        assert_eq!(g.demo.picks(), 0);
        assert_eq!(g.demo.stars, [0; 6]);
        assert!(g.history.is_empty());
    }
}
