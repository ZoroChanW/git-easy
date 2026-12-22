use super::*;
use gpui::{AnyElement, MouseButton};

#[derive(Clone)]
pub enum Act {
    Discard(FileEntry),
    UndoCommit,
    AbortMerge,
    DropStash(usize),
}

#[derive(Clone, Copy, PartialEq)]
pub enum FormKind {
    NewBranch,
    Identity,
    SignIn,
    Clone,
    Remote,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ChooseKind {
    Switch,
    Merge,
}

#[derive(Clone)]
pub enum Dialog {
    Confirm { title: String, body: String, ok: String, act: Act },
    Form { title: String, body: String, fields: Vec<(String, Entity<InputState>)>, ok: String, kind: FormKind },
    Choose { title: String, items: Vec<(String, String)>, kind: ChooseKind },
    Lfs { picks: Vec<bool> },
    Trash { items: Vec<git::TrashEntry> },
    Info { title: String, lines: Vec<String> },
}

fn home() -> String {
    std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()
}

impl GitEasy {
    pub(super) fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.notify();
    }

    /// Run a git action, show its message, then refresh.
    pub(super) fn task(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> git::GResult<String> + Send + 'static,
    ) {
        self.run(label, window, cx, work, |this, res, window, cx| {
            match res {
                Ok(m) => this.set_ok(if m.trim().is_empty() { "Done.".to_string() } else { m }),
                Err(e) => this.set_err(e),
            }
            this.refresh(window, cx, false);
        });
    }

    fn field(&mut self, window: &mut Window, cx: &mut Context<Self>, ph: &str, val: &str, masked: bool) -> Entity<InputState> {
        let (ph, val) = (ph.to_string(), val.to_string());
        cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(val).masked(masked))
    }

    pub(super) fn open_confirm(&mut self, title: &str, body: &str, ok: &str, act: Act, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Confirm { title: title.into(), body: body.into(), ok: ok.into(), act });
        cx.notify();
    }

    pub(super) fn open_new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.field(window, cx, "for example: new-enemy", "", false);
        f.update(cx, |s, cx| s.focus(window, cx));
        self.dialog = Some(Dialog::Form {
            title: "New branch".into(),
            body: "A branch is your own copy of the work. Experiment freely, merge it back later.".into(),
            fields: vec![("Branch name".into(), f)],
            ok: "Create and switch".into(),
            kind: FormKind::NewBranch,
        });
        cx.notify();
    }

    pub(super) fn open_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (n, e) = self.repo.as_ref().map(|r| (r.st.user_name.clone(), r.st.user_email.clone())).unwrap_or_default();
        let (gn, ge) = git::global_identity();
        let n = n.unwrap_or(gn);
        let e = e.unwrap_or(ge);
        let a = self.field(window, cx, "Your name", &n, false);
        let b = self.field(window, cx, "you@example.com", &e, false);
        self.dialog = Some(Dialog::Form {
            title: "Who are you?".into(),
            body: "Git stamps your name on every save so friends know who made a change.".into(),
            fields: vec![("Name".into(), a), ("Email".into(), b)],
            ok: "Save".into(),
            kind: FormKind::Identity,
        });
        cx.notify();
    }

    pub(super) fn open_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &self.repo else { return };
        let Some((_, url)) = &r.st.remote else {
            self.set_err(git::GitError::msg("This project has no server yet."));
            return;
        };
        let host = git::remote_host(url).map(|h| h.0).unwrap_or_default();
        let a = self.field(window, cx, "GitHub username", "", false);
        let b = self.field(window, cx, "Personal access token", "", true);
        self.dialog = Some(Dialog::Form {
            title: format!("Sign in to {host}"),
            body: "Create a token on the website (Settings → Developer settings → Personal access tokens, with “repo” permission) and paste it here. It is stored by Git’s own credential helper.".into(),
            fields: vec![("Username".into(), a), ("Token".into(), b)],
            ok: "Save and test".into(),
            kind: FormKind::SignIn,
        });
        cx.notify();
    }

    pub(super) fn open_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.field(window, cx, "https://github.com/you/project.git", "", false);
        let b = self.field(window, cx, "Folder to put it in", &home(), false);
        let c = self.field(window, cx, "Name (optional)", "", false);
        self.dialog = Some(Dialog::Form {
            title: "Download a project".into(),
            body: "Paste the address of the repository (from the green “Code” button on GitHub).".into(),
            fields: vec![("Address".into(), a), ("Save inside".into(), b), ("Folder name".into(), c)],
            ok: "Download".into(),
            kind: FormKind::Clone,
        });
        cx.notify();
    }

    pub(super) fn open_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.field(window, cx, "https://github.com/you/project.git", "", false);
        self.dialog = Some(Dialog::Form {
            title: "Connect to a server".into(),
            body: "Paste the address of the (empty) repository you created online.".into(),
            fields: vec![("Address".into(), a)],
            ok: "Connect".into(),
            kind: FormKind::Remote,
        });
        cx.notify();
    }

    pub(super) fn open_branches(&mut self, kind: ChooseKind, cx: &mut Context<Self>) {
        let Some(r) = &self.repo else { return };
        let remote = r.st.remote.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| "origin".into());
        let items = r
            .st
            .branches
            .iter()
            .filter(|b| b.name != r.st.branch)
            .map(|b| {
                let label = if b.remote_only { format!("{}  (on server)", b.name) } else { b.name.clone() };
                let value = match (kind, b.remote_only) {
                    (ChooseKind::Merge, true) => format!("{remote}/{}", b.name),
                    _ => b.name.clone(),
                };
                (label, value)
            })
            .collect();
        self.dialog = Some(Dialog::Choose {
            title: if kind == ChooseKind::Switch { "Switch to branch".into() } else { format!("Merge into “{}”", r.st.branch) },
            items,
            kind,
        });
        cx.notify();
    }

    pub(super) fn open_lfs(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Lfs { picks: git::LFS_CHOICES.iter().map(|c| c.2).collect() });
        cx.notify();
    }

    pub(super) fn open_trash(&mut self, cx: &mut Context<Self>) {
        let Some(r) = &self.repo else { return };
        let items = git::list_trash(&r.gitdir);
        self.dialog = Some(Dialog::Trash { items });
        cx.notify();
    }

    pub(super) fn open_log(&mut self, cx: &mut Context<Self>) {
        let lines = git::COMMAND_LOG
            .lock()
            .map(|l| l.iter().rev().take(60).map(|e| format!("{} {}", if e.ok { "✓" } else { "✗" }, e.cmd)).collect::<Vec<_>>())
            .unwrap_or_default();
        let lines = if lines.is_empty() { vec!["Nothing yet — buttons that change something show their real git command here.".to_string()] } else { lines };
        self.dialog = Some(Dialog::Info { title: "What Git did".into(), lines });
        cx.notify();
    }

    pub(super) fn open_help(&mut self, cx: &mut Context<Self>) {
        let lines = [
            "Changes: tick the files to save, write a summary, press “Save selected changes”. That is a commit.",
            "Send ↑: uploads your saved work. Get ↓: downloads your friends’ work.",
            "Godot: scenes (.tscn/.tres) can’t be merged line by line. Close them in Godot before you Get, and save before you Get.",
            "Discarded files are copied to a safety folder for 30 days (Recover).",
        ];
        self.dialog = Some(Dialog::Info { title: "Quick help".into(), lines: lines.iter().map(|s| s.to_string()).collect() });
        cx.notify();
    }

    fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Dialog::Form { fields, kind, .. }) = self.dialog.clone() else { return };
        let v: Vec<String> = fields.iter().map(|(_, e)| e.read(cx).value().trim().to_string()).collect();
        self.dialog = None;
        let root = self.repo.as_ref().map(|r| r.root.clone());
        let remote = self.repo.as_ref().and_then(|r| r.st.remote.clone());
        match kind {
            FormKind::NewBranch => {
                let Some(root) = root else { return };
                let name = v[0].clone();
                self.task("Creating branch…", window, cx, move || git::create_branch(&root, &name));
            }
            FormKind::Identity => {
                let (n, e) = (v[0].clone(), v[1].clone());
                self.task("Saving…", window, cx, move || git::set_identity(&n, &e));
            }
            FormKind::SignIn => {
                let (Some(root), Some((_, url))) = (root, remote) else { return };
                let host = git::remote_host(&url).map(|h| h.0).unwrap_or_default();
                let (u, t) = (v[0].clone(), v[1].clone());
                self.task("Signing in…", window, cx, move || git::save_credentials(&root, &url, &host, &u, &t));
            }
            FormKind::Remote => {
                let Some(root) = root else { return };
                let existing = remote.map(|r| r.0);
                let url = v[0].clone();
                self.task("Connecting…", window, cx, move || git::set_remote(&root, &url, existing.as_deref()));
            }
            FormKind::Clone => {
                let url = v[0].clone();
                let parent = PathBuf::from(&v[1]);
                let name = if v[2].is_empty() {
                    url.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("project").trim_end_matches(".git").to_string()
                } else {
                    v[2].clone()
                };
                self.run("Downloading…", window, cx, move || git::clone_repo(&url, &parent, &name), |this, res, window, cx| match res {
                    Ok(p) => this.open_path(p, window, cx),
                    Err(e) => this.set_err(e),
                });
            }
        }
    }

    fn do_act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        let Some(r) = &self.repo else { return };
        let (root, gitdir) = (r.root.clone(), r.gitdir.clone());
        match act {
            Act::Discard(e) => self.task("Discarding…", window, cx, move || git::discard(&root, &gitdir, &e)),
            Act::UndoCommit => self.task("Undoing…", window, cx, move || git::undo_last_commit(&root)),
            Act::AbortMerge => self.task("Cancelling…", window, cx, move || git::abort_merge(&root)),
            Act::DropStash(i) => self.task("Deleting…", window, cx, move || git::stash_drop(&root, i)),
        }
    }

    fn choose(&mut self, kind: ChooseKind, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        let Some(r) = &self.repo else { return };
        let root = r.root.clone();
        match kind {
            ChooseKind::Switch => self.task("Switching…", window, cx, move || git::switch_branch(&root, &value)),
            ChooseKind::Merge => self.task("Merging…", window, cx, move || git::merge_branch(&root, &value, None)),
        }
    }

    pub(super) fn dialog_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.dialog.clone()?;
        let t = cx.theme().clone();
        let card = v_flex()
            .w(px(520.))
            .max_h(px(620.))
            .p_4()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .text_color(t.foreground)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let cancel = |cx: &mut Context<Self>| Button::new("dlg-cancel").label("Cancel").on_click(cx.listener(|this, _, _w, cx| this.close_dialog(cx)));
        let title = |s: &str| div().text_lg().font_weight(gpui::FontWeight::BOLD).child(s.to_string());
        let card = match d {
            Dialog::Confirm { title: ti, body, ok, act } => card
                .child(title(&ti))
                .child(div().text_sm().child(body))
                .child(h_flex().justify_end().gap_2().child(cancel(cx)).child(
                    Button::new("dlg-ok").danger().label(ok).on_click(cx.listener(move |this, _, w, cx| this.do_act(act.clone(), w, cx))),
                )),
            Dialog::Form { title: ti, body, fields, ok, .. } => card
                .child(title(&ti))
                .child(div().text_sm().text_color(t.muted_foreground).child(body))
                .children(fields.iter().map(|(l, e)| v_flex().gap_1().child(div().text_sm().child(l.clone())).child(Input::new(e))))
                .child(h_flex().justify_end().gap_2().child(cancel(cx)).child(
                    Button::new("dlg-ok").primary().label(ok).on_click(cx.listener(|this, _, w, cx| this.submit_form(w, cx))),
                )),
            Dialog::Choose { title: ti, items, kind } => card.child(title(&ti)).child(
                v_flex().id("choose").overflow_y_scroll().max_h(px(380.)).gap_0p5().children(if items.is_empty() {
                    vec![div().text_sm().text_color(t.muted_foreground).child("No other branches yet.").into_any_element()]
                } else {
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, (label, value))| {
                            div().id(("br", i)).px_3().py_2().rounded_md().cursor_pointer().hover(|s| s.bg(t.list_hover)).child(label)
                                .on_click(cx.listener(move |this, _, w, cx| this.choose(kind, value.clone(), w, cx)))
                                .into_any_element()
                        })
                        .collect()
                }),
            ).child(h_flex().justify_end().child(cancel(cx))),
            Dialog::Lfs { picks } => {
                let installed = git::lfs_installed();
                card.child(title("Large files (Git LFS)"))
                    .child(div().text_sm().text_color(t.muted_foreground).child("Big images, sounds and models make a repository slow. Pick what to store with LFS."))
                    .when(!installed, |d| d.child(div().text_sm().text_color(t.warning).child("Git LFS isn’t installed on this computer yet (git-lfs.com).")))
                    .child(
                        v_flex().id("lfs").max_h(px(320.)).overflow_y_scroll().children(git::LFS_CHOICES.iter().enumerate().map(|(i, c)| {
                            Checkbox::new(("lfs", i)).label(format!("{}   {}", c.0, c.1)).checked(picks[i]).on_click(cx.listener(move |this, v: &bool, _w, cx| {
                                if let Some(Dialog::Lfs { picks }) = &mut this.dialog {
                                    picks[i] = *v;
                                }
                                cx.notify();
                            }))
                        })),
                    )
                    .child(h_flex().justify_end().gap_2().child(cancel(cx)).child(
                        Button::new("dlg-ok").primary().label("Turn on").on_click(cx.listener(|this, _, w, cx| {
                            if let Some(Dialog::Lfs { picks }) = this.dialog.take() {
                                let pats: Vec<String> = git::LFS_CHOICES.iter().zip(picks).filter(|(_, p)| *p).map(|(c, _)| c.0.to_string()).collect();
                                if let Some(r) = &this.repo {
                                    let root = r.root.clone();
                                    this.task("Setting up LFS…", w, cx, move || git::setup_lfs(&root, &pats));
                                }
                            }
                        })),
                    ))
            }
            Dialog::Trash { items } => card
                .child(title("Recover discarded files"))
                .child(div().text_sm().text_color(t.muted_foreground).child("Kept for 30 days in a safety folder."))
                .child(v_flex().id("trash").max_h(px(360.)).overflow_y_scroll().gap_1().children(if items.is_empty() {
                    vec![div().text_sm().child("Nothing to recover.").into_any_element()]
                } else {
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, it)| {
                            let rel = it.rel.clone();
                            h_flex().gap_2().items_center().child(div().flex_1().truncate().text_sm().child(rel)).child(
                                Button::new(("restore", i)).small().label("Restore").on_click(cx.listener(move |this, _, w, cx| {
                                    this.dialog = None;
                                    if let Some(r) = &this.repo {
                                        let (root, it) = (r.root.clone(), it.clone());
                                        this.task("Restoring…", w, cx, move || git::restore_trash(&root, &it));
                                    }
                                })),
                            ).into_any_element()
                        })
                        .collect()
                }))
                .child(h_flex().justify_end().child(cancel(cx))),
            Dialog::Info { title: ti, lines } => card
                .child(title(&ti))
                .child(v_flex().id("info").max_h(px(380.)).overflow_y_scroll().gap_1().children(lines.into_iter().map(|l| div().text_sm().child(l))))
                .child(h_flex().justify_end().child(Button::new("dlg-close").primary().label("Close").on_click(cx.listener(|this, _, _w, cx| this.close_dialog(cx))))),
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.5))
                .occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _w, cx| this.close_dialog(cx)))
                .child(card)
                .into_any_element(),
        )
    }
}
