use super::*;
use gpui::{Bounds, Hsla, PathBuilder, Pixels, canvas, fill, hsla, point, rgb};

fn lane_color(i: usize, dark: bool) -> Hsla {
    let d = [0x58a6ff, 0x3fb950, 0xe3a008, 0xbc8cff, 0xf85149, 0x39c5cf];
    let l = [0x0969da, 0x1a7f37, 0x9a6700, 0x8250df, 0xcf222e, 0x1b7c83];
    let c = if dark { d[i % 6] } else { l[i % 6] };
    rgb(c).into()
}

impl GitEasy {
    pub(super) fn load_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &self.repo else { return };
        let (root, st) = (r.root.clone(), r.st.clone());
        self.run("Loading history…", window, cx, move || git::load_log(&root, &st, 500), |this, res, _w, _cx| match res {
            Ok(l) => {
                if let Some(r) = &mut this.repo {
                    r.log = Some(l);
                }
            }
            Err(e) => this.set_err(e),
        });
    }

    fn select_commit(&mut self, hash: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &mut self.repo else { return };
        r.sel_commit = Some(hash.clone());
        r.detail = None;
        r.cfile = None;
        r.cdiff = None;
        let root = r.root.clone();
        let h = hash.clone();
        self.run("Loading commit…", window, cx, move || git::commit_detail(&root, &h), move |this, res, window, cx| match res {
            Ok(d) => {
                let first = d.files.first().cloned();
                if let Some(r) = &mut this.repo {
                    if r.sel_commit.as_deref() == Some(hash.as_str()) {
                        r.detail = Some(d);
                        if first.is_some() {
                            this.select_commit_file(0, window, cx);
                        }
                    }
                }
            }
            Err(e) => this.set_err(e),
        });
    }

    fn select_commit_file(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = &mut self.repo else { return };
        let (Some(d), Some(h)) = (&r.detail, r.sel_commit.clone()) else { return };
        let Some(f) = d.files.get(idx).cloned() else { return };
        r.cfile = Some(idx);
        r.cdiff = None;
        let root = r.root.clone();
        self.run("Loading changes…", window, cx, move || git::commit_file_diff(&root, &h, &f), move |this, res, _w, _cx| {
            if let Some(r) = &mut this.repo {
                if r.cfile == Some(idx) {
                    match res {
                        Ok(d) => r.cdiff = Some(d),
                        Err(e) => this.set_err(e),
                    }
                }
            }
        });
    }

    pub(super) fn history_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let dark = self.dark;
        let r = self.repo.as_ref().unwrap();
        let Some(log) = &r.log else {
            return div().p_4().text_color(t.muted_foreground).child("Loading history…").into_any_element();
        };
        if log.commits.is_empty() {
            return v_flex().size_full().items_center().justify_center().gap_2()
                .child(div().text_xl().font_weight(gpui::FontWeight::BOLD).child("No history yet"))
                .child(div().text_color(t.muted_foreground).child("Save your first commit and it appears here."))
                .into_any_element();
        }
        let commits = std::rc::Rc::new(log.commits.clone());
        let graph = std::rc::Rc::new(log.graph.clone());
        let unpushed = log.unpushed.clone();
        let all_unpushed = log.all_unpushed;
        let n_incoming = log.incoming.len();
        let incoming: Vec<_> = log.incoming.iter().map(|c| (c.short.clone(), c.subject.clone(), c.author.clone())).collect();
        let gw = graph.iter().map(|g| g.lanes).max().unwrap_or(1).clamp(1, 8) as f32 * 14.0 + 10.0;
        let selected = r.sel_commit.clone();
        let t2 = t.clone();
        let list = uniform_list(
            "history",
            commits.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .map(|i| {
                        let c = commits[i].clone();
                        let row = graph.get(i).cloned();
                        let is_sel = selected.as_deref() == Some(c.hash.as_str());
                        let pushed_badge = all_unpushed || unpushed.contains(&c.hash);
                        let hash = c.hash.clone();
                        let t = t2.clone();
                        h_flex()
                            .id(("commit", i))
                            .h(px(46.))
                            .px_2()
                            .items_center()
                            .rounded_md()
                            .cursor_pointer()
                            .when(is_sel, |d| d.bg(t.list_active))
                            .hover(|s| s.bg(t.list_hover))
                            .on_click(cx.listener(move |this, _, w, cx| this.select_commit(hash.clone(), w, cx)))
                            .child(
                                canvas(|_, _, _| (), move |b: Bounds<Pixels>, _, window, _cx| {
                                    let Some(row) = &row else { return };
                                    let x = |lane: usize| b.origin.x + px(8.0 + lane.min(7) as f32 * 14.0);
                                    let (top, mid, bot) = (b.origin.y, b.origin.y + b.size.height / 2.0, b.origin.y + b.size.height);
                                    let mut seg = |x1: Pixels, y1: Pixels, x2: Pixels, y2: Pixels, col: Hsla, window: &mut Window| {
                                        let mut pb = PathBuilder::stroke(px(1.8));
                                        pb.move_to(point(x1, y1));
                                        pb.line_to(point(x2, y2));
                                        if let Ok(p) = pb.build() {
                                            window.paint_path(p, col);
                                        }
                                    };
                                    for &l in &row.through {
                                        seg(x(l), top, x(l), bot, lane_color(l, dark), window);
                                    }
                                    for &l in &row.top {
                                        seg(x(l), top, x(row.lane), mid, lane_color(l, dark), window);
                                    }
                                    for &l in &row.bottom {
                                        seg(x(row.lane), mid, x(l), bot, lane_color(l, dark), window);
                                    }
                                    let col = lane_color(row.lane, dark);
                                    let r = if row.bottom.len() > 1 { px(6.0) } else { px(4.5) };
                                    let c = point(x(row.lane), mid);
                                    if row.bottom.len() > 1 {
                                        window.paint_quad(fill(Bounds::new(point(c.x - r, c.y - r), gpui::size(r * 2.0, r * 2.0)), hsla(0., 0., 0., 0.0)).corner_radii(r).border_widths(px(1.2)).border_color(col));
                                    }
                                    let d = px(4.5);
                                    window.paint_quad(fill(Bounds::new(point(c.x - d, c.y - d), gpui::size(d * 2.0, d * 2.0)), col).corner_radii(d));
                                })
                                .w(px(gw))
                                .h_full(),
                            )
                            .child(
                                v_flex().flex_1().min_w_0()
                                    .child(div().truncate().text_sm().child(c.subject.clone()))
                                    .child(div().truncate().text_xs().text_color(t.muted_foreground).child(format!("{}  ·  {}", c.author, c.when_rel))),
                            )
                            .when(pushed_badge, |d| d.child(div().px_2().text_xs().text_color(t.success).child("not pushed")))
                    })
                    .collect()
            }),
        )
        .size_full();

        let detail = self.commit_detail_view(cx);
        h_flex()
            .size_full()
            .child(
                v_flex().w(px(430.)).h_full().border_r_1().border_color(t.border)
                    .when(n_incoming > 0, |d| {
                        d.child(
                            v_flex().p_2().gap_1().border_b_1().border_color(t.border)
                                .child(div().text_sm().font_weight(gpui::FontWeight::BOLD).text_color(t.info).child(format!("On the server, not downloaded yet ({n_incoming})")))
                                .children(incoming.iter().take(5).map(|(s, subj, a)| div().text_xs().truncate().child(format!("{s}  {subj}  —  {a}")))),
                        )
                    })
                    .child(div().flex_1().min_h_0().px_1().child(list)),
            )
            .child(div().flex_1().min_w_0().h_full().child(detail))
            .into_any_element()
    }

    fn commit_detail_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let r = self.repo.as_ref().unwrap();
        let Some(h) = &r.sel_commit else {
            return div().p_6().text_color(t.muted_foreground).child("Pick a commit to see what it changed.").into_any_element();
        };
        let info = r.log.as_ref().and_then(|l| l.commits.iter().find(|c| &c.hash == h)).cloned();
        let Some(info) = info else { return div().into_any_element() };
        let files: Vec<_> = r.detail.as_ref().map(|d| d.files.clone()).unwrap_or_default();
        let body = r.detail.as_ref().map(|d| d.body.clone()).unwrap_or_default();
        let cfile = r.cfile;
        let diff = r.cdiff.as_ref().map(|d| diff_list("cdiff", d.summary.as_deref().filter(|_| r.simple_view).unwrap_or(d), &t));
        let hash = info.hash.clone();
        v_flex()
            .size_full()
            .child(
                v_flex().p_3().gap_1().border_b_1().border_color(t.border)
                    .child(div().text_lg().font_weight(gpui::FontWeight::BOLD).child(info.subject.clone()))
                    .child(div().text_sm().text_color(t.muted_foreground).child(format!("{} <{}> · {} · {}", info.author, info.email, info.when_abs, info.short)))
                    .when(!body.trim().is_empty(), |d| d.child(div().text_sm().child(body.trim().to_string())))
                    .child(h_flex().gap_2().child(Button::new("copy-hash").ghost().xsmall().label("Copy ID").on_click(cx.listener(move |_this, _, _w, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                    })))),
            )
            .child(
                v_flex().id("cfiles").max_h(px(150.)).overflow_y_scroll().p_1().border_b_1().border_color(t.border)
                    .children(files.iter().enumerate().map(|(i, f)| {
                        let (label, col) = match f.status {
                            'A' => ("New", t.success),
                            'D' => ("Deleted", t.danger),
                            'R' => ("Renamed", t.warning),
                            _ => ("Edited", t.info),
                        };
                        h_flex().id(("cf", i)).px_2().py_0p5().gap_2().rounded_md().cursor_pointer()
                            .when(cfile == Some(i), |d| d.bg(t.list_active))
                            .hover(|s| s.bg(t.list_hover))
                            .on_click(cx.listener(move |this, _, w, cx| this.select_commit_file(i, w, cx)))
                            .child(div().w(px(56.)).text_xs().text_color(col).child(label))
                            .child(div().text_sm().truncate().child(f.path.clone()))
                    })),
            )
            .child(div().flex_1().min_h_0().child(match diff {
                Some(d) => d.into_any_element(),
                None => div().p_4().text_color(t.muted_foreground).child("…").into_any_element(),
            }))
            .into_any_element()
    }
}
