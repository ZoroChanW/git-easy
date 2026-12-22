use crate::git::{self, ChangeKind, DiffKind, FileEntry, ParsedDiff, RepoState};
use gpui::{
    App, ClipboardItem, Context, Entity, IntoElement, PathPromptOptions, SharedString, Window,
    div, prelude::*, px, uniform_list, ParentElement, Styled,
};
use gpui_component::{
    ActiveTheme, Icon, Sizable, Theme, ThemeMode,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
    h_flex, v_flex,
    input::{Input, InputState},
    spinner::Spinner,
};
use gpui_kit_assets::IconName;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

mod dialogs;
mod splash;
mod history;
use dialogs::*;

// ---------------------------------------------------------------- config

fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("git-easy-gpui")
}

pub fn load_theme_dark() -> bool {
    std::fs::read_to_string(config_dir().join("settings.txt"))
        .map(|s| !s.contains("theme=light"))
        .unwrap_or(true)
}

fn save_theme(dark: bool) {
    let d = config_dir();
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::write(d.join("settings.txt"), format!("theme={}\n", if dark { "dark" } else { "light" }));
}

fn load_recent() -> Vec<PathBuf> {
    std::fs::read_to_string(config_dir().join("recent.txt"))
        .map(|s| s.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

fn save_recent(list: &[PathBuf]) {
    let d = config_dir();
    let _ = std::fs::create_dir_all(&d);
    let text: Vec<String> = list.iter().map(|p| p.display().to_string()).collect();
    let _ = std::fs::write(d.join("recent.txt"), text.join("\n"));
}

// ---------------------------------------------------------------- state

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    History,
}

struct Repo {
    root: PathBuf,
    gitdir: PathBuf,
    st: RepoState,
    selected: Option<String>,
    checked: HashSet<String>,
    diff: Option<ParsedDiff>,
    simple_view: bool,
    summary: Entity<InputState>,
    desc: Entity<InputState>,
    log: Option<git::LogData>,
    sel_commit: Option<String>,
    detail: Option<git::CommitDetail>,
    cfile: Option<usize>,
    cdiff: Option<ParsedDiff>,
}

#[derive(Clone)]
struct Status {
    ok: bool,
    text: String,
    err: Option<git::GitError>,
    show_details: bool,
}

pub struct GitEasy {
    dark: bool,
    recent: Vec<PathBuf>,
    repo: Option<Repo>,
    tab: Tab,
    busy: usize,
    busy_label: String,
    status: Option<Status>,
    dialog: Option<Dialog>,
    splash: u8,
}

impl GitEasy {
    pub fn new(start: Option<String>, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut me = GitEasy {
            dark,
            recent: load_recent(),
            repo: None,
            tab: Tab::Changes,
            busy: 0,
            busy_label: String::new(),
            status: None,
            dialog: None,
            splash: 1,
        };
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(2100)).await;
            let _ = this.update(cx, |this, cx| { this.splash = 2; cx.notify(); });
            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
            let _ = this.update(cx, |this, cx| { this.splash = 0; cx.notify(); });
        })
        .detach();
        if let Some(p) = start {
            me.open_path(PathBuf::from(p), window, cx);
        }
        me
    }

    // ---------------------------------------------------------- async helper

    fn run<T: Send + 'static>(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.busy += 1;
        self.busy_label = label.to_string();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let out = cx.background_executor().spawn(async move { work() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = this.busy.saturating_sub(1);
                done(this, out, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn set_ok(&mut self, text: impl Into<String>) {
        self.status = Some(Status { ok: true, text: text.into(), err: None, show_details: false });
    }

    fn set_err(&mut self, e: git::GitError) {
        self.status = Some(Status { ok: false, text: e.friendly.clone(), err: Some(e), show_details: false });
    }

    // ---------------------------------------------------------- repo actions

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a project folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |this, window, cx| this.open_path(p, window, cx));
                }
            }
        })
        .detach();
    }

    fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let p = path.clone();
        self.run("Opening…", window, cx, move || git::open(&p), move |this, res, window, cx| match res {
            Ok((root, gitdir)) => this.enter_repo(root, gitdir, window, cx),
            Err(git::OpenError::NotRepo) => {
                this.set_err(git::GitError::msg(format!(
                    "“{}” is not a Git project yet. Use “Start a new project here” to turn it into one.",
                    path.display()
                )));
            }
            Err(git::OpenError::Other(e)) => this.set_err(e),
        });
    }

    fn init_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Folder to turn into a Git project".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(p) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |this, window, cx| {
                        let q = p.clone();
                        this.run("Creating project…", window, cx, move || git::init(&q), move |this, res, window, cx| match res {
                            Ok(_) => this.open_path(p, window, cx),
                            Err(e) => this.set_err(e),
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn enter_repo(&mut self, root: PathBuf, gitdir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.recent.retain(|p| p != &root);
        self.recent.insert(0, root.clone());
        self.recent.truncate(10);
        save_recent(&self.recent);
        let summary = cx.new(|cx| InputState::new(window, cx).placeholder("Summary (required)"));
        let desc = cx.new(|cx| InputState::new(window, cx).placeholder("Description (optional)"));
        self.repo = Some(Repo {
            root: root.clone(),
            gitdir: gitdir.clone(),
            st: RepoState {
                branch: String::new(), detached: false, head: None, upstream: None, ahead: 0, behind: 0,
                files: vec![], truncated: false, in_progress: None, remote: None, user_name: None,
                user_email: None, branches: vec![], incoming_files: vec![], godot: None, stashes: vec![],
            },
            selected: None,
            checked: HashSet::new(),
            diff: None,
            simple_view: true,
            summary,
            desc,
            log: None,
            sel_commit: None,
            detail: None,
            cfile: None,
            cdiff: None,
        });
        self.tab = Tab::Changes;
        self.refresh(window, cx, true);
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>, first: bool) {
        let Some(r) = &self.repo else { return };
        let (root, gitdir) = (r.root.clone(), r.gitdir.clone());
        self.run("Refreshing…", window, cx, move || git::load_state(&root, &gitdir), move |this, res, window, cx| {
            match res {
                Ok(st) => {
                    if let Some(r) = &mut this.repo {
                        let paths: HashSet<_> = st.files.iter().map(|f| f.path.clone()).collect();
                        if first {
                            r.checked = paths.clone();
                        } else {
                            r.checked.retain(|p| paths.contains(p));
                            for f in &st.files {
                                if !r.st.files.iter().any(|o| o.path == f.path) {
                                    r.checked.insert(f.path.clone());
                                }
                            }
                        }
                        if let Some(sel) = &r.selected {
                            if !paths.contains(sel) {
                                r.selected = None;
                                r.diff = None;
                            }
                        }
                        r.st = st;
                    }
                    if first {
                        let first_file = this.repo.as_ref().and_then(|r| r.st.files.first().cloned());
                        if let Some(f) = first_file {
                            this.select_file(f, window, cx);
                        }
                    }
                }
                Err(e) => this.set_err(e),
            }
            if this.tab == Tab::History {
                this.load_log(window, cx);
            }
        });
    }

    fn select_file(&mut self, f: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &mut self.repo else { return };
        r.selected = Some(f.path.clone());
        r.diff = None;
        let (root, has_head) = (r.root.clone(), r.st.has_commits());
        let path = f.path.clone();
        self.run("Loading changes…", window, cx, move || git::working_diff(&root, &f, has_head), move |this, res, _w, _cx| {
            if let Some(r) = &mut this.repo {
                if r.selected.as_deref() == Some(path.as_str()) {
                    match res {
                        Ok(d) => r.diff = Some(d),
                        Err(e) => this.set_err(e),
                    }
                }
            }
        });
    }

    fn do_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &self.repo else { return };
        let summary = r.summary.read(cx).value().to_string();
        let desc = r.desc.read(cx).value().to_string();
        let entries: Vec<FileEntry> = r.st.files.iter().filter(|f| r.checked.contains(&f.path)).cloned().collect();
        let root = r.root.clone();
        let merging = r.st.in_progress.is_some();
        self.run("Saving…", window, cx, move || git::commit(&root, &summary, &desc, &entries, merging), |this, res, window, cx| match res {
            Ok(m) => {
                this.set_ok(m);
                if let Some(r) = &this.repo {
                    r.summary.update(cx, |s, cx| s.set_value("", window, cx));
                    r.desc.update(cx, |s, cx| s.set_value("", window, cx));
                }
                this.refresh(window, cx, true);
            }
            Err(e) => this.set_err(e),
        });
    }

    fn net_op(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: fn(&Path, &RepoState) -> git::GResult<String>,
    ) {
        let Some(r) = &self.repo else { return };
        let (root, st) = (r.root.clone(), r.st.clone());
        self.run(label, window, cx, move || f(&root, &st), |this, res, window, cx| {
            match res {
                Ok(m) => this.set_ok(if m.trim().is_empty() { "Done.".to_string() } else { m }),
                Err(e) => this.set_err(e),
            }
            this.refresh(window, cx, false);
        });
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        save_theme(self.dark);
        Theme::change(if self.dark { ThemeMode::Dark } else { ThemeMode::Light }, Some(window), cx);
    }
}

// ---------------------------------------------------------------- views

fn kind_color(k: ChangeKind, cx: &App) -> gpui::Hsla {
    let t = cx.theme();
    match k {
        ChangeKind::New => t.success,
        ChangeKind::Modified => t.info,
        ChangeKind::Deleted => t.danger,
        ChangeKind::Renamed => t.warning,
        ChangeKind::Conflict => t.danger,
    }
}

impl Render for GitEasy {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let body = if self.repo.is_some() { self.repo_view(window, cx).into_any_element() } else { self.welcome(window, cx).into_any_element() };
        let overlay = self.dialog_overlay(cx);
        let splash = self.splash_view(cx);
        v_flex()
            .relative()
            .size_full()
            .bg(t.background)
            .text_color(t.foreground)
            .child(div().flex_1().min_h_0().child(body))
            .child(self.status_bar(cx))
            .children(overlay)
            .children(splash)
    }
}

impl GitEasy {
    fn welcome(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let recent: Vec<_> = self.recent.iter().cloned().collect();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_3xl().font_weight(gpui::FontWeight::BOLD).child("Git Easy"))
            .child(div().text_color(t.muted_foreground).child("Save your work, share it with friends — without the scary parts."))
            .child(
                h_flex()
                    .gap_3()
                    .child(Button::new("open").primary().icon(Icon::new(IconName::FolderOpen)).label("Open a project folder").on_click(cx.listener(|this, _, w, cx| this.pick_folder(w, cx))))
                    .child(Button::new("clone").icon(Icon::new(IconName::CloudDownload)).label("Download a project").on_click(cx.listener(|this, _, w, cx| this.open_clone(w, cx))))
                    .child(Button::new("init").icon(Icon::new(IconName::FolderPlus)).label("Start a new project here").on_click(cx.listener(|this, _, w, cx| this.init_here(w, cx)))),
            )
            .child(
                v_flex().w(px(520.)).gap_1().children(recent.into_iter().enumerate().map(|(i, p)| {
                    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let full = p.display().to_string();
                    let p2 = p.clone();
                    h_flex()
                        .id(("recent", i))
                        .px_3()
                        .py_2()
                        .gap_3()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(move |this, _, w, cx| this.open_path(p2.clone(), w, cx)))
                        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(name))
                        .child(div().text_sm().text_color(t.muted_foreground).child(full))
                })),
            )
    }

    fn status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let busy = self.busy > 0;
        let label = self.busy_label.clone();
        let st = self.status.clone();
        h_flex()
            .h(px(30.))
            .px_3()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(t.border)
            .bg(t.sidebar)
            .child(if busy {
                h_flex().gap_2().child(Spinner::new().small()).child(div().text_sm().child(label)).into_any_element()
            } else if let Some(s) = st {
                let col = if s.ok { t.success } else { t.danger };
                let text: SharedString = s.text.clone().into();
                h_flex()
                    .gap_2()
                    .child(div().text_sm().text_color(col).child(text))
                    .when(s.err.as_ref().map(|e| e.kind == git::ErrKind::Auth).unwrap_or(false), |d| {
                        d.child(Button::new("signin").xsmall().primary().label("Sign in help").on_click(cx.listener(|this, _, w, cx| this.open_sign_in(w, cx))))
                    })
                    .when(s.err.as_ref().map(|e| e.kind == git::ErrKind::DirtyTree).unwrap_or(false), |d| {
                        d.child(Button::new("sap").xsmall().primary().label("Set aside and pull").on_click(cx.listener(|this, _, w, cx| this.net_op("Getting updates…", w, cx, git::stash_and_pull))))
                    })
                    .when(s.err.is_some(), |d| {
                        d.child(Button::new("copy-err").ghost().xsmall().label("Copy details").on_click(cx.listener(|this, _, _w, cx| {
                            if let Some(Status { err: Some(e), .. }) = &this.status {
                                cx.write_to_clipboard(ClipboardItem::new_string(e.raw.clone()));
                            }
                        })))
                    })
                    .into_any_element()
            } else {
                div().text_sm().text_color(t.muted_foreground).child("Ready").into_any_element()
            })
    }

    fn repo_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let r = self.repo.as_ref().unwrap();
        let branch = if r.st.detached { "(detached)".to_string() } else { r.st.branch.clone() };
        let (ahead, behind) = (r.st.ahead, r.st.behind);
        let name = r.root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let dark = self.dark;
        let tab = self.tab;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(px(48.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border)
                    .child(Button::new("home").ghost().icon(Icon::new(IconName::ChevronLeft)).label("Projects").on_click(cx.listener(|this, _, _w, cx| { this.repo = None; cx.notify(); })))
                    .child(div().font_weight(gpui::FontWeight::BOLD).child(name))
                    .child(Button::new("branch").icon(Icon::new(IconName::GitBranch)).label(format!("{branch}")).tooltip("Switch branch").on_click(cx.listener(|this, _, _w, cx| this.open_branches(ChooseKind::Switch, cx))))
                    .child(Button::new("newbranch").ghost().icon(Icon::new(IconName::Plus)).tooltip("New branch").on_click(cx.listener(|this, _, w, cx| this.open_new_branch(w, cx))))
                    .child(Button::new("merge").ghost().icon(Icon::new(IconName::GitMerge)).label("Merge").on_click(cx.listener(|this, _, _w, cx| this.open_branches(ChooseKind::Merge, cx))))
                    .child(div().flex_1())
                    .child(Button::new("fetch").icon(Icon::new(IconName::RefreshCw)).label("Check").tooltip("Look for news from the server").on_click(cx.listener(|this, _, w, cx| this.net_op("Checking…", w, cx, |r, _| git::fetch(r)))))
                    .child(Button::new("pull").icon(Icon::new(IconName::Download)).label(format!("Get {behind}")).on_click(cx.listener(|this, _, w, cx| this.net_op("Getting updates…", w, cx, git::pull))))
                    .child(Button::new("push").primary().icon(Icon::new(IconName::Upload)).label(format!("Send {ahead}")).on_click(cx.listener(|this, _, w, cx| this.net_op("Sending…", w, cx, git::push))))
                    .child(Button::new("refresh").ghost().icon(Icon::new(IconName::RotateCw)).tooltip("Refresh").on_click(cx.listener(|this, _, w, cx| this.refresh(w, cx, false))))
                    .child(Button::new("who").ghost().icon(Icon::new(IconName::User)).tooltip("Your name and email").on_click(cx.listener(|this, _, w, cx| this.open_identity(w, cx))))
                    .child(Button::new("glog").ghost().icon(Icon::new(IconName::Terminal)).tooltip("What Git did").on_click(cx.listener(|this, _, _w, cx| this.open_log(cx))))
                    .child(Button::new("help").ghost().icon(Icon::new(IconName::CircleQuestionMark)).on_click(cx.listener(|this, _, _w, cx| this.open_help(cx))))
                    .child(Button::new("theme").ghost().icon(Icon::new(if dark { IconName::Sun } else { IconName::Moon })).on_click(cx.listener(|this, _, w, cx| this.toggle_theme(w, cx)))),
            )
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .gap_1()
                    .child(Button::new("tab-changes").icon(Icon::new(IconName::FilePen)).when(tab == Tab::Changes, |b| b.primary()).ghost_if(tab != Tab::Changes).label("Changes").on_click(cx.listener(|this, _, _w, cx| { this.tab = Tab::Changes; cx.notify(); })))
                    .child(Button::new("tab-history").icon(Icon::new(IconName::Clock)).when(tab == Tab::History, |b| b.primary()).ghost_if(tab != Tab::History).label("History").on_click(cx.listener(|this, _, w, cx| { this.tab = Tab::History; this.load_log(w, cx); cx.notify(); }))),
            )
            .child(div().flex_1().min_h_0().child(match tab {
                Tab::Changes => self.changes_tab(window, cx).into_any_element(),
                Tab::History => self.history_tab(window, cx).into_any_element(),
            }))
    }

    fn changes_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let r = self.repo.as_ref().unwrap();
        let files = r.st.files.clone();
        let selected = r.selected.clone();
        let n_checked = r.checked.len();
        let summary = r.summary.clone();
        let desc = r.desc.clone();
        let merging = r.st.in_progress.is_some();
        let godot = r.st.godot;
        let incoming_scenes: Vec<String> = r.st.incoming_files.iter().filter(|p| git::is_scene_file(p)).cloned().collect();
        let stashes = r.st.stashes.clone();
        let has_remote = r.st.remote.is_some();
        let banner = |color: gpui::Hsla| v_flex().m_2().p_2().gap_1().rounded_md().border_1().border_color(color).bg(color.opacity(0.12));
        let list = files.iter().enumerate().map(|(i, f)| {
            let f2 = f.clone();
            let path = f.path.clone();
            let is_sel = selected.as_deref() == Some(f.path.as_str());
            let checked = r.checked.contains(&f.path);
            let p2 = path.clone();
            let f3 = f.clone();
            h_flex()
                .id(("file", i))
                .px_2()
                .py_1()
                .gap_2()
                .items_center()
                .rounded_md()
                .cursor_pointer()
                .when(is_sel, |d| d.bg(t.list_active))
                .hover(|s| s.bg(t.list_hover))
                .on_click(cx.listener(move |this, _, w, cx| this.select_file(f2.clone(), w, cx)))
                .child(Checkbox::new(("chk", i)).checked(checked).on_click(cx.listener(move |this, c: &bool, _w, cx| {
                    if let Some(r) = &mut this.repo {
                        if *c { r.checked.insert(p2.clone()); } else { r.checked.remove(&p2); }
                    }
                    cx.notify();
                })))
                .child(div().w(px(56.)).text_xs().text_color(kind_color(f.kind, cx)).child(f.kind.label()))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(path))
                .child(Button::new(("disc", i)).ghost().xsmall().icon(Icon::new(IconName::Trash)).tooltip("Throw away this change").on_click(cx.listener(move |this, _, _w, cx| {
                    cx.stop_propagation();
                    let name = f3.path.clone();
                    this.open_confirm(
                        "Throw away this change?",
                        &format!("“{name}” goes back to how it was at the last save. A safety copy is kept for 30 days (Recover)."),
                        "Throw away",
                        Act::Discard(f3.clone()),
                        cx,
                    );
                })))
        });
        h_flex()
            .size_full()
            .child(
                v_flex()
                    .w(px(380.))
                    .h_full()
                    .border_r_1()
                    .border_color(t.border)
                    .when(merging, |d| {
                        d.child(banner(t.warning)
                            .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).child("An update is being combined with your work"))
                            .child(div().text_xs().child("Fix files marked Conflict, then save. Or cancel and go back."))
                            .child(h_flex().child(Button::new("abort").xsmall().danger().label("Cancel the update").on_click(cx.listener(|this, _, _w, cx| {
                                this.open_confirm("Cancel the update?", "Everything goes back how it was before the update.", "Cancel update", Act::AbortMerge, cx);
                            })))))
                    })
                    .when(godot.map(|g| !g.all_ok()).unwrap_or(false), |d| {
                        d.child(banner(t.info)
                            .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).child("This is a Godot project."))
                            .child(div().text_xs().child("One click makes Git stop breaking your scenes (.tscn) and ignore the .godot cache."))
                            .child(h_flex().child(Button::new("godot").xsmall().primary().label("Set up for Godot").on_click(cx.listener(|this, _, w, cx| {
                                if let Some(r) = &this.repo {
                                    let root = r.root.clone();
                                    this.task("Setting up for Godot…", w, cx, move || git::setup_godot(&root));
                                }
                            })))))
                    })
                    .when(!incoming_scenes.is_empty(), |d| {
                        d.child(banner(t.warning)
                            .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).child("Godot files changed on the server:"))
                            .children(incoming_scenes.iter().take(5).map(|p| div().text_xs().child(p.clone())))
                            .child(div().text_xs().child("Close them in Godot before you Get ↓.")))
                    })
                    .child(
                        div().px_3().py_2().text_sm().text_color(t.muted_foreground).child(if files.is_empty() {
                            "No changes — everything is saved.".to_string()
                        } else {
                            format!("{} changed file(s), {} selected", files.len(), n_checked)
                        }),
                    )
                    .child(v_flex().id("files").flex_1().min_h_0().overflow_y_scroll().px_2().gap_0p5().children(list))
                    .when(!stashes.is_empty(), |d| {
                        d.child(v_flex().p_2().gap_1().border_t_1().border_color(t.border)
                            .child(div().text_xs().text_color(t.muted_foreground).child("Set aside"))
                            .children(stashes.iter().map(|st| {
                                let (i, msg) = (st.index, st.message.clone());
                                h_flex().gap_1().items_center()
                                    .child(div().flex_1().truncate().text_sm().child(format!("{msg} · {}", st.when_rel)))
                                    .child(Button::new(("sp", i)).xsmall().label("Put back").on_click(cx.listener(move |this, _, w, cx| {
                                        if let Some(r) = &this.repo { let root = r.root.clone(); this.task("Putting back…", w, cx, move || git::stash_pop(&root, i)); }
                                    })))
                                    .child(Button::new(("sd", i)).xsmall().ghost().icon(Icon::new(IconName::X)).on_click(cx.listener(move |this, _, _w, cx| {
                                        this.open_confirm("Delete set-aside changes?", "They will be gone for good.", "Delete", Act::DropStash(i), cx);
                                    })))
                            })))
                    })
                    .child(
                        h_flex().p_2().gap_1().flex_wrap().border_t_1().border_color(t.border)
                            .child(Button::new("undo").xsmall().ghost().icon(Icon::new(IconName::Undo2)).label("Undo last save").on_click(cx.listener(|this, _, _w, cx| {
                                this.open_confirm("Undo the last save?", "Your files stay as they are; only the save (commit) is undone.", "Undo", Act::UndoCommit, cx);
                            })))
                            .child(Button::new("aside").xsmall().ghost().icon(Icon::new(IconName::Archive)).label("Set changes aside").on_click(cx.listener(|this, _, w, cx| {
                                if let Some(r) = &this.repo { let root = r.root.clone(); this.task("Setting aside…", w, cx, move || git::stash_push(&root, "Set aside")); }
                            })))
                            .child(Button::new("recover").xsmall().ghost().icon(Icon::new(IconName::ArchiveRestore)).label("Recover").on_click(cx.listener(|this, _, _w, cx| this.open_trash(cx))))
                            .child(Button::new("lfs").xsmall().ghost().icon(Icon::new(IconName::HardDrive)).label("Large files").on_click(cx.listener(|this, _, _w, cx| this.open_lfs(cx))))
                            .when(!has_remote, |d| d.child(Button::new("remote").xsmall().primary().label("Connect to server").on_click(cx.listener(|this, _, w, cx| this.open_remote(w, cx))))),
                    )
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .border_t_1()
                            .border_color(t.border)
                            .child(Input::new(&summary))
                            .child(Input::new(&desc))
                            .child(Button::new("commit").primary().w_full().label("Save selected changes (commit)").on_click(cx.listener(|this, _, w, cx| this.do_commit(w, cx)))),
                    ),
            )
            .child(v_flex().flex_1().min_w_0().h_full().child(self.diff_header(cx)).child(div().flex_1().min_h_0().child(self.diff_view(cx))))
    }

    fn diff_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let r = self.repo.as_ref().unwrap();
        let Some(sel) = r.selected.clone() else { return div().into_any_element() };
        let entry = r.st.files.iter().find(|f| f.path == sel).cloned();
        let has_summary = r.diff.as_ref().map(|d| d.summary.is_some()).unwrap_or(false);
        let simple = r.simple_view;
        let conflict = entry.as_ref().map(|e| e.kind == ChangeKind::Conflict).unwrap_or(false);
        let (p1, p2, p3) = (sel.clone(), sel.clone(), sel.clone());
        h_flex().px_3().py_2().gap_2().items_center().border_b_1().border_color(t.border)
            .child(div().font_weight(gpui::FontWeight::BOLD).child(sel))
            .child(div().flex_1())
            .when(has_summary, |d| {
                d.child(Button::new("v-simple").xsmall().when(simple, |b| b.primary()).label("Simple view").on_click(cx.listener(|this, _, _w, cx| { if let Some(r) = &mut this.repo { r.simple_view = true; } cx.notify(); })))
                 .child(Button::new("v-lines").xsmall().when(!simple, |b| b.primary()).label("Line by line").on_click(cx.listener(|this, _, _w, cx| { if let Some(r) = &mut this.repo { r.simple_view = false; } cx.notify(); })))
            })
            .when(conflict, |d| {
                d.child(Button::new("mine").xsmall().label("Keep mine").on_click(cx.listener(move |this, _, w, cx| {
                    if let Some(r) = &this.repo { let (root, p) = (r.root.clone(), p1.clone()); this.task("Resolving…", w, cx, move || git::resolve_with(&root, &p, true)); }
                })))
                .child(Button::new("theirs").xsmall().label("Keep theirs").on_click(cx.listener(move |this, _, w, cx| {
                    if let Some(r) = &this.repo { let (root, p) = (r.root.clone(), p2.clone()); this.task("Resolving…", w, cx, move || git::resolve_with(&root, &p, false)); }
                })))
                .child(Button::new("resolved").xsmall().primary().label("Mark resolved").on_click(cx.listener(move |this, _, w, cx| {
                    if let Some(r) = &this.repo { let (root, p) = (r.root.clone(), p3.clone()); this.task("Resolving…", w, cx, move || git::mark_resolved(&root, &p)); }
                })))
            })
            .into_any_element()
    }

    fn diff_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let mono = t.mono_font_family.clone();
        let Some(r) = &self.repo else { return div().into_any_element() };
        let Some(d) = &r.diff else {
            return div().p_4().text_color(t.muted_foreground).child(if r.selected.is_some() { "Loading…" } else { "Pick a file to see what changed." }).into_any_element();
        };
        let d = if r.simple_view { d.summary.as_deref().unwrap_or(d) } else { d };
        diff_list("diff", d, &t).into_any_element()
    }
}

fn diff_list(id: &'static str, d: &ParsedDiff, t: &Theme) -> impl IntoElement {
    {
        let mono = t.mono_font_family.clone();
        let t = t.clone();
        let lines: std::rc::Rc<Vec<git::DiffLine>> = std::rc::Rc::new(d.lines.clone());
        let n = lines.len();
        let t2 = t.clone();
        uniform_list(id, n, move |range, _w, _cx| {
            range
                .map(|i| {
                    let l = &lines[i];
                    let (bg, fg, sign) = match l.kind {
                        DiffKind::Add | DiffKind::Theirs => (Some(t2.success.opacity(0.18)), t2.foreground, "+"),
                        DiffKind::Remove | DiffKind::Mine => (Some(t2.danger.opacity(0.18)), t2.foreground, "-"),
                        DiffKind::Hunk => (Some(t2.info.opacity(0.14)), t2.info, " "),
                        DiffKind::Note => (None, t2.muted_foreground, " "),
                        DiffKind::Marker => (Some(t2.warning.opacity(0.2)), t2.warning, " "),
                        DiffKind::Context => (None, t2.foreground, " "),
                    };
                    let num = |v: Option<u32>| v.map(|x| x.to_string()).unwrap_or_default();
                    h_flex()
                        .h(px(20.))
                        .px_2()
                        .gap_2()
                        .when_some(bg, |d, c| d.bg(c))
                        .text_color(fg)
                        .child(div().w(px(40.)).text_right().text_xs().text_color(t2.muted_foreground).child(num(l.old)))
                        .child(div().w(px(40.)).text_right().text_xs().text_color(t2.muted_foreground).child(num(l.new)))
                        .child(div().w(px(10.)).child(sign))
                        .child(div().whitespace_nowrap().child(l.text.clone()))
                })
                .collect()
        })
        .font_family(mono)
        .text_sm()
        .size_full()
    }
}

trait GhostIf {
    fn ghost_if(self, cond: bool) -> Self;
}
impl GhostIf for Button {
    fn ghost_if(self, cond: bool) -> Self {
        if cond { self.ghost() } else { self }
    }
}
