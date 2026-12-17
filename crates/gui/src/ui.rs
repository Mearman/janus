//! The GPUI view. All rules live in `model`; all process handling in `job`.

use crate::job::{self, Job, Update};
use crate::model::{self, Form, OutputKind};
use gpui::{
    div, prelude::*, px, rgb, App, ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent,
    SharedString, Window,
};
use janus_core::device::{self, BlockDevice};
use janus_core::event::{Event, NullReporter};
use janus_core::runner::LocalRunner;
use janus_core::Arch;
use std::collections::VecDeque;

// One palette, used everywhere. Text on BG and SURFACE is at least 7:1.
const BG: u32 = 0x14161c;
const SURFACE: u32 = 0x232733;
const BORDER: u32 = 0x3a4054;
const FG: u32 = 0xe8eaf0;
const MUTED: u32 = 0xa4abc0;
const ACCENT: u32 = 0x7aa2f7;
const ON_ACCENT: u32 = 0x0b1020;
const DANGER: u32 = 0xff8a8a;
const OK: u32 = 0x8fd694;

const LOG_LINES: usize = 300;

// ---------------------------------------------------------------- text field

pub struct TextField {
    pub text: String,
    placeholder: SharedString,
    focus: FocusHandle,
    id: SharedString,
}

impl TextField {
    pub fn new(
        id: &'static str,
        text: &str,
        placeholder: &'static str,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            text: text.to_string(),
            placeholder: placeholder.into(),
            focus: cx.focus_handle(),
            id: id.into(),
        }
    }

    /// Apply one key press to a text value. Returns true if it changed.
    pub fn apply_key(
        text: &mut String,
        key: &str,
        key_char: Option<&str>,
        paste: Option<&str>,
    ) -> bool {
        if let Some(p) = paste {
            let clean: String = p.chars().filter(|c| !c.is_control()).collect();
            text.push_str(&clean);
            return !clean.is_empty();
        }
        if key == "backspace" {
            return text.pop().is_some();
        }
        match key_char {
            Some(c) if !c.is_empty() && !c.chars().any(|ch| ch.is_control()) => {
                text.push_str(c);
                true
            }
            _ => false,
        }
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let shown: SharedString = if self.text.is_empty() {
            self.placeholder.clone()
        } else {
            SharedString::from(format!("{}{}", self.text, if focused { "▏" } else { "" }))
        };
        div()
            .id(self.id.clone())
            .track_focus(&self.focus)
            .w_full()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(if focused { ACCENT } else { BORDER }))
            .text_color(rgb(if self.text.is_empty() { MUTED } else { FG }))
            .cursor_text()
            .overflow_hidden()
            .on_click(cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                let k = &ev.keystroke;
                let paste = if (k.modifiers.control || k.modifiers.platform) && k.key == "v" {
                    cx.read_from_clipboard()
                        .and_then(|c: ClipboardItem| c.text())
                } else {
                    None
                };
                if (k.modifiers.control || k.modifiers.platform) && paste.is_none() {
                    return;
                }
                if TextField::apply_key(
                    &mut this.text,
                    &k.key,
                    k.key_char.as_deref(),
                    paste.as_deref(),
                ) {
                    cx.notify();
                }
            }))
            .child(shown)
    }
}

// ----------------------------------------------------------------- main view

struct Progress {
    stage: String,
    index: usize,
    total: usize,
    log: VecDeque<String>,
    warnings: Vec<String>,
    result: Option<Result<String, String>>,
}

pub struct JanusApp {
    form: Form,
    output_path: Entity<TextField>,
    image_size: Entity<TextField>,
    packages: Entity<TextField>,
    confirm: Entity<TextField>,
    workdir: Entity<TextField>,
    devices: Vec<BlockDevice>,
    device_error: Option<String>,
    notice: Option<String>,
    job: Option<Job>,
    progress: Option<Progress>,
    root_blocked: bool,
    /// Replaces the normal helper command (tests only).
    helper_override: Option<Vec<String>>,
}

impl JanusApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".into());
        let form = Form::new(&home);
        let output_path =
            cx.new(|cx| TextField::new("out-path", &form.output_path, "/path/to/output.iso", cx));
        let image_size = cx.new(|cx| TextField::new("img-size", &form.image_size_mib, "4096", cx));
        let packages =
            cx.new(|cx| TextField::new("packages", "", "e.g. htop vim git (optional)", cx));
        let confirm =
            cx.new(|cx| TextField::new("confirm", "", "type the drive path, e.g. /dev/sdb", cx));
        let workdir = cx.new(|cx| TextField::new("workdir", &form.workdir, "/path/to/cache", cx));

        // Poll the running job a few times a second.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                break;
            }
        })
        .detach();

        let mut app = Self {
            form,
            output_path,
            image_size,
            packages,
            confirm,
            workdir,
            devices: Vec::new(),
            device_error: None,
            notice: None,
            job: None,
            progress: None,
            root_blocked: job::running_as_root(),
            helper_override: None,
        };
        app.refresh_devices();
        app
    }

    fn refresh_devices(&mut self) {
        match device::list(&LocalRunner::default(), &NullReporter) {
            Ok(d) => {
                self.devices = d;
                self.device_error = None;
                // Forget a selection that disappeared.
                if let Some(sel) = &self.form.selected_device {
                    if !self.devices.iter().any(|d| &d.path == sel) {
                        self.form.selected_device = None;
                    }
                }
            }
            Err(e) => {
                self.devices.clear();
                self.device_error = Some(format!("Could not list drives: {e:#}"));
            }
        }
    }

    /// Copy what the text fields hold into the form.
    fn sync(&mut self, cx: &App) {
        self.form.output_path = self.output_path.read(cx).text.clone();
        self.form.image_size_mib = self.image_size.read(cx).text.clone();
        self.form.packages = self.packages.read(cx).text.clone();
        self.form.confirm = self.confirm.read(cx).text.clone();
        self.form.workdir = self.workdir.read(cx).text.clone();
    }

    fn running(&self) -> bool {
        self.job.is_some()
    }

    fn set_output(&mut self, kind: OutputKind, cx: &mut Context<Self>) {
        self.sync(cx);
        self.form.set_output(kind);
        let path = self.form.output_path.clone();
        self.output_path.update(cx, |f, _| f.text = path);
        self.confirm.update(cx, |f, _| f.text.clear());
        if kind == OutputKind::Drive {
            self.refresh_devices();
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.sync(cx);
        if self.running() || self.root_blocked {
            return;
        }
        match self.form.to_spec() {
            Err(p) => self.notice = Some(p.join(" ")),
            Ok(spec) => {
                self.notice = None;
                self.progress = Some(Progress {
                    stage: "Starting…".into(),
                    index: 0,
                    total: 0,
                    log: VecDeque::new(),
                    warnings: Vec::new(),
                    result: None,
                });
                let helper = self
                    .helper_override
                    .clone()
                    .unwrap_or_else(job::helper_command);
                self.job = Some(job::start(helper, spec));
            }
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(j) = &self.job {
            j.cancel();
            if let Some(p) = &mut self.progress {
                p.stage = "Cancelling…".into();
            }
            cx.notify();
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        let mut changed = false;
        let mut finished = false;
        while let Ok(u) = job.rx.try_recv() {
            changed = true;
            let Some(p) = &mut self.progress else {
                continue;
            };
            match u {
                Update::Event(Event::Stage { index, total, name }) => {
                    p.stage = name;
                    p.index = index;
                    p.total = total;
                }
                Update::Event(Event::Log { line }) => {
                    p.log.push_back(line);
                    while p.log.len() > LOG_LINES {
                        p.log.pop_front();
                    }
                }
                Update::Event(Event::Warning { message }) => p.warnings.push(message),
                Update::Event(Event::Done { .. }) => {}
                Update::Finished(r) => {
                    p.result = Some(r);
                    finished = true;
                }
            }
        }
        if finished {
            self.job = None;
        }
        if changed {
            cx.notify();
        }
    }
}

fn section(title: &'static str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(rgb(SURFACE))
        .child(div().text_sm().text_color(rgb(MUTED)).child(title))
}

fn chip_style(
    selected: bool,
    enabled: bool,
) -> impl Fn(gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    move |d| {
        let d = d
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { BORDER }));
        let d = if selected {
            d.bg(rgb(ACCENT)).text_color(rgb(ON_ACCENT))
        } else {
            d.bg(rgb(BG)).text_color(rgb(FG))
        };
        if enabled {
            d.cursor_pointer()
        } else {
            d.opacity(0.4)
        }
    }
}

impl Render for JanusApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        let running = self.running();
        let problems = self.form.problems();
        let can_start = problems.is_empty() && !running && !self.root_blocked;

        // Distribution + variants + architectures.
        let distros: Vec<_> = janus_core::adapters::ids()
            .iter()
            .copied()
            .map(|d| {
                let sel = self.form.distro == d;
                chip_style(sel, !running)(div().id(SharedString::from(format!("distro-{d}"))))
                    .child(d)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.running() {
                            this.form.set_distro(d);
                            cx.notify();
                        }
                    }))
            })
            .collect();
        let variants: Vec<_> = janus_core::adapters::get(&self.form.distro)
            .map(|ad| {
                ad.variants()
                    .iter()
                    .map(|v| {
                        let sel = self.form.has_variant(v.id);
                        let id_str = v.id;
                        chip_style(sel, !running)(
                            div().id(SharedString::from(format!("variant-{id_str}"))),
                        )
                        .child(format!("{} ({})", v.label, v.id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.running() {
                                this.form.toggle_variant(id_str);
                                cx.notify();
                            }
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let variant_help = if self.form.selected_variants().len() > 1 {
            "Combined medium: every chosen variant shares common files and gets its own GRUB menu entry."
        } else {
            "Select multiple variants to combine them onto one medium."
        };
        let archs = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(Arch::ALL.map(|arch| {
                chip_style(self.form.has_arch(arch), !running)(
                    div().id(SharedString::from(format!("arch-{arch}"))),
                )
                .child(format!("{arch} ({})", arch.machine()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.running() {
                        this.form.toggle_arch(arch);
                        cx.notify();
                    }
                }))
            }));

        // Output kind.
        let outputs = OutputKind::ALL.map(|k| {
            let sel = self.form.output == k;
            chip_style(sel, !running)(div().id(SharedString::from(format!("out-{k:?}"))))
                .child(k.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.running() {
                        this.set_output(k, cx);
                    }
                }))
        });

        let mut output_section = section("Output").child(div().flex().gap_2().children(outputs));
        match self.form.output {
            OutputKind::Iso | OutputKind::Image => {
                output_section = output_section.child(self.output_path.clone());
                if self.form.output == OutputKind::Image {
                    output_section = output_section
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("Image size (MiB)"),
                        )
                        .child(self.image_size.clone());
                }
            }
            OutputKind::Drive => {
                output_section = output_section.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(DANGER))
                                .child("Everything on the chosen drive will be erased."),
                        )
                        .child(
                            chip_style(false, !running)(div().id("refresh-drives"))
                                .child("Refresh")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.running() {
                                        this.refresh_devices();
                                        cx.notify();
                                    }
                                })),
                        ),
                );
                if let Some(e) = &self.device_error {
                    output_section =
                        output_section.child(div().text_color(rgb(DANGER)).child(e.clone()));
                } else if self.devices.is_empty() {
                    output_section = output_section.child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("No drives found. Plug one in and press Refresh."),
                    );
                }
                for (i, dev) in self.devices.iter().enumerate() {
                    let selectable = model::device_selectable(dev);
                    let selected = self.form.selected_device.as_deref() == Some(dev.path.as_str());
                    let mut card = div()
                        .id(SharedString::from(format!("dev-{i}")))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if selected { ACCENT } else { BORDER }))
                        .bg(rgb(BG))
                        .child(div().text_color(rgb(FG)).child(model::describe_device(dev)));
                    for line in model::describe_partitions(dev) {
                        card = card.child(div().text_sm().text_color(rgb(MUTED)).child(line));
                    }
                    if let Err(why) = &selectable {
                        card = card
                            .child(div().text_sm().text_color(rgb(DANGER)).child(why.clone()))
                            .opacity(0.7);
                    } else {
                        card = card.cursor_pointer();
                    }
                    let dev_c = dev.clone();
                    output_section =
                        output_section.child(card.on_click(cx.listener(move |this, _, _, cx| {
                            if this.running() {
                                return;
                            }
                            match this.form.select_device(&dev_c) {
                                Ok(()) => {
                                    this.notice = None;
                                    this.confirm.update(cx, |f, _| {
                                        if f.text != dev_c.path {
                                            f.text.clear();
                                        }
                                    });
                                }
                                Err(e) => this.notice = Some(e),
                            }
                            cx.notify();
                        })));
                }
                if let Some(sel) = &self.form.selected_device {
                    output_section = output_section
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(format!("To confirm, type {sel} below.")),
                        )
                        .child(self.confirm.clone());
                }
            }
        }

        // Persistence.
        let persistence = model::PERSISTENCE.map(|p| {
            let allowed = self.form.persistence_allowed(p);
            let sel = self.form.persistence == p;
            chip_style(sel, allowed && !running)(
                div().id(SharedString::from(format!("pers-{p:?}"))),
            )
            .child(model::persistence_label(p))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.running() && this.form.persistence_allowed(p) {
                    this.form.persistence = p;
                    cx.notify();
                }
            }))
        });

        let form_col = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(560.))
            .child(
                section("Distribution").child(div().flex().flex_wrap().gap_2().children(distros)),
            )
            .child(
                section("Variants")
                    .child(div().flex().flex_wrap().gap_2().children(variants))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(variant_help)),
            )
            .child(section("Architectures").child(archs))
            .child(output_section)
            .child(
                section("Persistence")
                    .child(div().flex().gap_2().children(persistence))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(model::persistence_help(self.form.persistence)),
                    ),
            )
            .child(
                section("Extra packages")
                    .child(self.packages.clone())
                    .child(div().text_sm().text_color(rgb(MUTED)).child(
                    "Installed on every architecture; ones that do not exist for one are skipped.",
                )),
            )
            .child(section("Work directory").child(self.workdir.clone()));

        // Right-hand column: action and progress.
        let button_label = match (self.form.output, &self.form.selected_device) {
            (OutputKind::Drive, Some(d)) => format!("Erase {d} and write"),
            _ => "Build".to_string(),
        };
        let mut action = div().flex().flex_col().gap_2();
        if self.root_blocked {
            action = action.child(div().text_color(rgb(DANGER)).child(
                "janus-gui is running as root. Start it as a normal user; it asks for permission only when it needs to.",
            ));
        }
        if !can_start && !running {
            for p in &problems {
                action = action.child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("• {p}")),
                );
            }
        }
        if let Some(n) = &self.notice {
            action = action.child(div().text_color(rgb(DANGER)).child(n.clone()));
        }
        let go = div()
            .id("build")
            .px_4()
            .py_2()
            .rounded_md()
            .text_color(rgb(ON_ACCENT))
            .bg(rgb(if self.form.output == OutputKind::Drive {
                DANGER
            } else {
                ACCENT
            }))
            .child(button_label);
        let go = if can_start {
            go.cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        } else {
            go.opacity(0.4)
        };
        let mut buttons = div().flex().gap_2().child(go);
        if running {
            buttons = buttons.child(
                div()
                    .id("cancel")
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_color(rgb(FG))
                    .cursor_pointer()
                    .child("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );
        }
        action = action.child(buttons);

        let mut status = div().flex().flex_col().gap_2().flex_1().min_w(px(0.));
        if let Some(p) = &self.progress {
            let frac = if p.total > 0 {
                p.index as f32 / p.total as f32
            } else {
                0.0
            };
            status = status
                .child(div().text_color(rgb(FG)).child(if p.total > 0 {
                    format!("{} ({}/{})", p.stage, p.index, p.total)
                } else {
                    p.stage.clone()
                }))
                .child(
                    div()
                        .h(px(8.))
                        .w_full()
                        .rounded_md()
                        .bg(rgb(SURFACE))
                        .child(
                            div()
                                .h_full()
                                .rounded_md()
                                .bg(rgb(ACCENT))
                                .w(gpui::relative(frac.clamp(0.0, 1.0))),
                        ),
                );
            for w in &p.warnings {
                status = status.child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xf2c46d))
                        .child(format!("warning: {w}")),
                );
            }
            match &p.result {
                Some(Ok(out)) => {
                    status = status.child(div().text_color(rgb(OK)).child(format!("Done: {out}")))
                }
                Some(Err(e)) => {
                    status =
                        status.child(div().text_color(rgb(DANGER)).child(format!("Failed: {e}")))
                }
                None => {}
            }
            let lines: Vec<SharedString> = p
                .log
                .iter()
                .map(|l| SharedString::from(l.clone()))
                .collect();
            status = status.child(
                div()
                    .id("log")
                    .flex_1()
                    .min_h(px(200.))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(SURFACE))
                    .overflow_y_scroll()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .children(lines),
            );
        } else {
            status = status.child(
                div()
                    .text_color(rgb(MUTED))
                    .child("Choose what to build, then press Build. Progress appears here."),
            );
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_3()
                    .child(div().text_xl().child("janus"))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("bootable Linux for several CPU architectures"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .flex_1()
                    .min_h(px(0.))
                    .child(div().id("form").overflow_y_scroll().child(form_col))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .flex_1()
                            .min_w(px(0.))
                            .child(action)
                            .child(status),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use janus_core::device::{BlockDevice, Partition};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    /// A stand-in for janus-helper: reads the request, then plays back `body`. It is a shell script, so the tests that use it run on Unix hosts only.
    #[cfg(unix)]
    fn fake_helper(name: &str, body: &str) -> std::path::PathBuf {
        let p =
            std::env::temp_dir().join(format!("janus-fake-helper-{name}-{}", std::process::id()));
        std::fs::write(&p, format!("#!/bin/sh\nread request\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn usb() -> BlockDevice {
        BlockDevice {
            path: "/dev/sdb".into(),
            size_bytes: 32_010_928_128,
            model: Some("Flash Drive".into()),
            transport: Some("usb".into()),
            removable: true,
            partitions: vec![Partition {
                path: "/dev/sdb1".into(),
                size_bytes: 32_000_000_000,
                fstype: Some("vfat".into()),
                label: None,
                mountpoints: vec![],
            }],
        }
    }

    fn open(cx: &mut TestAppContext) -> gpui::WindowHandle<JanusApp> {
        // Tests may run as root in CI containers; the real guard is tested in `job`.
        std::env::set_var("JANUS_ALLOW_ROOT", "1");
        cx.add_window(|_, cx| JanusApp::new(cx))
    }

    fn use_helper(
        cx: &mut TestAppContext,
        w: gpui::WindowHandle<JanusApp>,
        path: &std::path::Path,
    ) {
        let cmd = vec![path.to_string_lossy().into_owned()];
        w.update(cx, |app, _, _| app.helper_override = Some(cmd))
            .unwrap();
    }

    #[cfg(unix)]
    fn wait_for_result(
        cx: &mut TestAppContext,
        w: gpui::WindowHandle<JanusApp>,
    ) -> Result<String, String> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let r = w
                .update(cx, |app, _, cx| {
                    app.poll(cx);
                    app.progress.as_ref().and_then(|p| p.result.clone())
                })
                .unwrap();
            if let Some(r) = r {
                return r;
            }
            assert!(Instant::now() < deadline, "job never finished");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[gpui::test]
    #[cfg(unix)]
    fn a_drive_is_never_written_without_the_typed_confirmation(cx: &mut TestAppContext) {
        let helper = fake_helper(
            "never",
            r#"echo '{"msg":"finished","output":"/dev/sdb","error":null}'"#,
        );
        let w = open(cx);
        use_helper(cx, w, &helper);
        w.update(cx, |app, _, cx| {
            app.set_output(OutputKind::Drive, cx);
            let dev = usb();
            app.devices = vec![dev.clone()];
            app.form.select_device(&dev).unwrap();
            // Pressing Build with no confirmation typed must do nothing.
            app.start(cx);
            assert!(app.job.is_none(), "job started without confirmation");
            assert!(app.notice.is_some());
        })
        .unwrap();
        // A wrong confirmation is refused too.
        w.update(cx, |app, _, cx| {
            app.confirm.update(cx, |f, _| f.text = "/dev/sdc".into());
            app.start(cx);
            assert!(app.job.is_none(), "job started with the wrong drive typed");
        })
        .unwrap();
        // The right one starts it.
        w.update(cx, |app, _, cx| {
            app.confirm.update(cx, |f, _| f.text = "/dev/sdb".into());
            app.start(cx);
            assert!(app.job.is_some());
        })
        .unwrap();
        assert_eq!(wait_for_result(cx, w), Ok("/dev/sdb".into()));
        let _ = std::fs::remove_file(helper);
    }

    #[gpui::test]
    #[cfg(unix)]
    fn progress_and_warnings_reach_the_view(cx: &mut TestAppContext) {
        let helper = fake_helper(
            "progress",
            r#"echo '{"msg":"event","event":{"kind":"stage","index":2,"total":4,"name":"Preparing arm64 system"}}'
echo '{"msg":"event","event":{"kind":"warning","message":"package x is not available for arm64; skipped"}}'
echo '{"msg":"event","event":{"kind":"log","line":"hello from the helper"}}'
echo '{"msg":"finished","output":"/home/me/janus.iso","error":null}'"#,
        );
        let w = open(cx);
        use_helper(cx, w, &helper);
        w.update(cx, |app, _, cx| {
            app.output_path
                .update(cx, |f, _| f.text = "/home/me/janus.iso".into());
            app.start(cx);
            assert!(app.running());
        })
        .unwrap();
        assert_eq!(wait_for_result(cx, w), Ok("/home/me/janus.iso".into()));
        w.update(cx, |app, _, _| {
            let p = app.progress.as_ref().unwrap();
            assert_eq!((p.index, p.total), (2, 4));
            assert_eq!(p.stage, "Preparing arm64 system");
            assert_eq!(p.warnings.len(), 1);
            assert!(p.log.iter().any(|l| l == "hello from the helper"));
            assert!(!app.running(), "job handle must be released when finished");
        })
        .unwrap();
        let _ = std::fs::remove_file(helper);
    }

    #[gpui::test]
    #[cfg(unix)]
    fn failures_are_reported_and_a_new_build_can_start(cx: &mut TestAppContext) {
        let helper = fake_helper(
            "fail",
            r#"echo '{"msg":"finished","output":null,"error":"request refused: output path: /etc/x is inside a protected system directory"}'"#,
        );
        let w = open(cx);
        use_helper(cx, w, &helper);
        w.update(cx, |app, _, cx| {
            app.output_path
                .update(cx, |f, _| f.text = "/home/me/janus.iso".into());
            app.start(cx);
        })
        .unwrap();
        let r = wait_for_result(cx, w);
        assert!(matches!(&r, Err(e) if e.contains("refused")), "{r:?}");
        w.update(cx, |app, _, cx| {
            assert!(!app.running());
            app.start(cx);
            assert!(app.running(), "after a failure the user can try again");
        })
        .unwrap();
        let _ = std::fs::remove_file(helper);
    }

    /// Drives a real build through the real `janus-helper` binary, observing
    /// live progress as it arrives. Needs network, root-capable tooling and a
    /// few minutes, so it only runs on request:
    ///   JANUS_REAL_HELPER=target/release/janus-helper JANUS_REAL_WORKDIR=/work \
    ///     cargo test -p janus-gui -- --ignored real_helper
    #[gpui::test]
    #[ignore = "runs a real Alpine build; set JANUS_REAL_HELPER and JANUS_REAL_WORKDIR"]
    fn real_helper_build_reports_live_progress(cx: &mut TestAppContext) {
        let helper = std::path::PathBuf::from(
            std::env::var("JANUS_REAL_HELPER").expect("JANUS_REAL_HELPER"),
        );
        let workdir = std::env::var("JANUS_REAL_WORKDIR").expect("JANUS_REAL_WORKDIR");
        let out = std::env::temp_dir().join(format!("janus-gui-real-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let iso = out.join("gui.iso");

        let w = open(cx);
        use_helper(cx, w, &helper);
        w.update(cx, |app, _, cx| {
            app.form.distro = "alpine".into();
            app.form.chosen = vec![Arch::Amd64];
            app.output_path
                .update(cx, |f, _| f.text = iso.to_string_lossy().into_owned());
            app.workdir.update(cx, |f, _| f.text = workdir.clone());
            app.start(cx);
            assert!(app.job.is_some(), "did not start: {:?}", app.notice);
        })
        .unwrap();

        // Poll like the UI does, remembering every stage and the log growth.
        let deadline = Instant::now() + Duration::from_secs(1800);
        let mut stages: Vec<String> = Vec::new();
        let mut saw_log_before_finish = false;
        let result = loop {
            let (stage, logged, result) = w
                .update(cx, |app, _, cx| {
                    app.poll(cx);
                    let p = app.progress.as_ref().unwrap();
                    (p.stage.clone(), p.log.len(), p.result.clone())
                })
                .unwrap();
            if stages.last() != Some(&stage) {
                stages.push(stage);
            }
            if result.is_none() && logged > 0 {
                saw_log_before_finish = true;
            }
            if let Some(r) = result {
                break r;
            }
            assert!(
                Instant::now() < deadline,
                "build never finished: {stages:?}"
            );
            std::thread::sleep(Duration::from_millis(100));
        };
        eprintln!("stages seen: {stages:?}");
        assert_eq!(result, Ok(iso.to_string_lossy().into_owned()));
        // A cached build can pass the first stage between two polls, so require
        // the stages that always take time rather than a fixed count.
        assert!(
            stages.iter().any(|s| s.starts_with("Preparing amd64")),
            "saw {stages:?}"
        );
        assert!(
            stages.iter().any(|s| s == "Writing output"),
            "saw {stages:?}"
        );
        assert!(
            saw_log_before_finish,
            "no log lines arrived while the build was running"
        );
        assert!(
            std::fs::metadata(&iso).unwrap().len() > 1_000_000,
            "ISO missing or tiny"
        );
        let _ = std::fs::remove_dir_all(out);
    }

    #[gpui::test]
    fn invalid_forms_do_not_start_and_explain_why(cx: &mut TestAppContext) {
        let w = open(cx);
        w.update(cx, |app, _, cx| {
            app.form.chosen.clear();
            app.start(cx);
            assert!(!app.running());
            assert!(app.notice.as_deref().unwrap_or("").contains("architecture"));
        })
        .unwrap();
    }

    #[gpui::test]
    fn the_view_renders_for_every_output_kind(cx: &mut TestAppContext) {
        let w = open(cx);
        for kind in OutputKind::ALL {
            w.update(cx, |app, _, cx| {
                app.devices = vec![usb()];
                app.set_output(kind, cx);
            })
            .unwrap();
            // Drawing must not panic for any state.
            cx.update(|cx| cx.refresh_windows());
            cx.run_until_parked();
        }
    }

    #[test]
    fn typing_edits_text_and_ignores_control_keys() {
        let mut t = String::from("/de");
        assert!(TextField::apply_key(&mut t, "v", Some("v"), None));
        assert_eq!(t, "/dev");
        assert!(TextField::apply_key(&mut t, "backspace", None, None));
        assert_eq!(t, "/de");
        assert!(
            !TextField::apply_key(&mut t, "enter", Some("\n"), None),
            "newline must not be inserted"
        );
        assert!(!TextField::apply_key(&mut t, "escape", None, None));
        assert!(TextField::apply_key(&mut t, "v", None, Some("v/sdb\n")));
        assert_eq!(t, "/dev/sdb", "pasted control characters are dropped");
        let mut e = String::new();
        assert!(!TextField::apply_key(&mut e, "backspace", None, None));
    }
}
