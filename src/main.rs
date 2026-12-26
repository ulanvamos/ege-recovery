#![windows_subsystem = "windows"]
//! Turkish desktop interface.

use eframe::egui::{self, Color32, RichText};
use ege_recovery::disks::{self, Disk};
use ege_recovery::error::Result;
use ege_recovery::fs::{Chance, DeletedFile, ScanResult, Watch};
use ege_recovery::media::{Group, group_of};
use ege_recovery::recover::{self, Recovered};
use ege_recovery::source::{Source, is_device};
use ege_recovery::{fs, human, imaging, local_date, photorec, salvage, windows};
use egui_extras::{Column, TableBuilder};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PREVIEW_LIMIT: usize = 256 << 20;

enum Message {
    Progress(String, Option<f32>),
    Disks(Result<Vec<Disk>>),
    Scanned(String, Result<ScanResult>),
    Saved(PathBuf, Result<Vec<Recovered>>),
    Played(Result<Vec<Recovered>>),
    Copied(PathBuf, Result<imaging::State>),
    Preview(usize, Option<egui::ColorImage>, &'static str),
}

#[derive(Clone)]
struct Choice {
    label: String,
    path: String,
    ssd: bool,
    health: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Chance,
    Folder,
    Size,
    Date,
}

/// Lets a background job report and notice the stop button.
struct Reporter {
    sender: Sender<Message>,
    context: egui::Context,
    stop: Arc<AtomicBool>,
    last: Mutex<Instant>,
}

impl Reporter {
    fn send(&self, message: Message) {
        let _ = self.sender.send(message);
        self.context.request_repaint();
    }
    fn progress(&self, text: impl FnOnce() -> String, part: Option<f32>) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed() > Duration::from_millis(100) {
            *last = Instant::now();
            self.send(Message::Progress(text(), part));
        }
    }
    fn share(&self, text: &str, done: u64, total: u64) {
        self.progress(|| text.into(), Some(done as f32 / total.max(1) as f32));
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

struct App {
    sender: Sender<Message>,
    receiver: Receiver<Message>,
    stop: Arc<AtomicBool>,
    busy: bool,
    message: String,
    error: Option<String>,
    part: Option<f32>,
    choices: Vec<Choice>,
    chosen: usize,
    scanned: String,
    files: Arc<Vec<DeletedFile>>,
    view: Vec<usize>,
    selected: BTreeSet<usize>,
    anchor: usize,
    search: String,
    group: Option<Group>,
    chance: Option<Chance>,
    sort: (Sort, bool),
    preview_busy: bool,
    preview_of: Option<usize>,
    picture: Option<egui::TextureHandle>,
    picture_note: String,
    temp: Option<PathBuf>,
    admin: bool,
    /// A copy given on the command line is scanned right away.
    scan_next: bool,
}

impl App {
    fn new(context: &egui::Context) -> Self {
        let (sender, receiver) = channel();
        let mut app = Self {
            sender, receiver,
            stop: Arc::default(),
            busy: false,
            message: "Bir disk seçip taramayı başlatın.".into(),
            error: None,
            part: None,
            choices: vec![],
            chosen: 0,
            scanned: String::new(),
            files: Arc::default(),
            view: vec![],
            selected: BTreeSet::new(),
            anchor: 0,
            search: String::new(),
            group: None,
            chance: None,
            sort: (Sort::Chance, false),
            preview_busy: false,
            preview_of: None,
            picture: None,
            picture_note: String::new(),
            temp: None,
            admin: windows::is_admin(),
            scan_next: false,
        };
        app.load_disks(context);
        if let Some(path) = std::env::args().nth(1) {
            app.add_image(Path::new(&path));
            app.scan_next = true;
        }
        app
    }

    fn run(&mut self, context: &egui::Context, text: &str, job: impl FnOnce(&Reporter) -> Message + Send + 'static) {
        self.busy = true;
        self.part = None;
        self.message = text.into();
        self.stop = Arc::default();
        let reporter = Reporter {
            sender: self.sender.clone(),
            context: context.clone(),
            stop: self.stop.clone(),
            last: Mutex::new(Instant::now()),
        };
        std::thread::spawn(move || {
            let message = job(&reporter);
            reporter.send(message);
        });
    }

    fn load_disks(&mut self, context: &egui::Context) {
        self.run(context, "Diskler aranıyor…", |_| Message::Disks(disks::list()));
    }

    fn add_image(&mut self, path: &Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.choices.push(Choice { label: format!("Disk kopyası: {name}"), path: path.to_string_lossy().into(), ssd: false, health: String::new() });
        self.chosen = self.choices.len() - 1;
    }

    fn receive(&mut self, context: &egui::Context) {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                Message::Progress(text, part) => {
                    if !self.stop.load(Ordering::Relaxed) {
                        (self.message, self.part) = (text, part);
                    }
                    continue;
                }
                Message::Preview(index, picture, note) => {
                    self.preview_busy = false;
                    if self.preview_of == Some(index) {
                        self.picture = picture.map(|p| context.load_texture("önizleme", p, Default::default()));
                        self.picture_note = note.into();
                    }
                    continue;
                }
                Message::Disks(Ok(list)) => {
                    let images: Vec<Choice> = self.choices.drain(..).filter(|c| !is_device(&c.path)).collect();
                    for d in list {
                        let kind = if d.is_ssd() { "SSD" } else if d.media == "HDD" { "Hard disk" } else { d.bus.as_str() };
                        let base = Choice { label: format!("{}, {}, {kind}", d.name, human(d.size)), path: d.path(), ssd: d.is_ssd(), health: d.health.clone() };
                        self.choices.push(base.clone());
                        for letter in &d.letters {
                            self.choices.push(Choice { label: format!("      {letter}: sürücüsü"), path: format!(r"\\.\{letter}:"), ..base.clone() });
                        }
                    }
                    self.choices.extend(images);
                    if self.chosen >= self.choices.len() || is_device(&self.choices[self.chosen].path) {
                        self.chosen = self.choices.iter().rposition(|c| !is_device(&c.path)).unwrap_or(0);
                    }
                    self.message = "Bir disk seçip taramayı başlatın.".into();
                }
                Message::Scanned(path, Ok(result)) => {
                    let good = result.files.iter().filter(|f| f.chance == Chance::Likely).count();
                    self.message = format!(
                        "{}{} silinmiş dosya bulundu, {good} tanesi kurtarılabilir görünüyor. {}",
                        if result.stopped { "Tarama yarıda kaldı. " } else { "" }, result.files.len(), result.notes.join(" ")
                    );
                    self.scanned = path;
                    self.files = Arc::new(result.files);
                    self.selected.clear();
                    self.refresh();
                }
                Message::Saved(folder, Ok(results)) => {
                    self.message = format!("Kaydedildi. {}", summary(&results));
                    windows::open(&folder.to_string_lossy());
                }
                Message::Played(Ok(results)) => {
                    if let Some(r) = results.first() {
                        self.message = format!("{}. {}", r.outcome.label(), r.reason);
                        if let Some(path) = r.extra.as_ref().or(r.output.as_ref()) {
                            windows::open(&path.to_string_lossy());
                        }
                    }
                }
                Message::Copied(path, Ok(state)) => {
                    if state.done {
                        let bad = state.bad_bytes();
                        self.message = if bad > 0 { format!("Kopya tamamlandı. Okunamayan alan: {}.", human(bad)) } else { "Kopya tamamlandı, diskin tamamı okundu.".into() };
                        self.add_image(&path);
                    } else {
                        self.message = "Kopya yarıda kaldı. Aynı dosyayı seçerek devam edebilirsiniz.".into();
                    }
                }
                Message::Disks(Err(e)) | Message::Scanned(_, Err(e)) | Message::Saved(_, Err(e)) | Message::Played(Err(e)) | Message::Copied(_, Err(e)) => {
                    self.message = "İşlem tamamlanamadı.".into();
                    self.error = Some(e.to_string());
                }
            }
            self.busy = false;
            self.part = None;
        }
        if self.scan_next && !self.busy {
            self.scan_next = false;
            self.scan(context);
        }
    }

    fn refresh(&mut self) {
        let (files, text) = (&self.files, self.search.to_lowercase());
        self.view = (0..files.len())
            .filter(|&i| {
                let f = &files[i];
                self.chance.is_none_or(|c| f.chance == c)
                    && self.group.is_none_or(|g| group_of(&f.name) == g)
                    && (text.is_empty() || f.path().to_lowercase().contains(&text))
            })
            .collect();
        let rank = |f: &DeletedFile| (f.chance as u8, Group::ALL.iter().position(|&g| g == group_of(&f.name)));
        match self.sort.0 {
            Sort::Name => self.view.sort_by_cached_key(|&i| files[i].name.to_lowercase()),
            Sort::Folder => self.view.sort_by_cached_key(|&i| files[i].folder.to_lowercase()),
            Sort::Size => self.view.sort_by_key(|&i| files[i].size),
            Sort::Date => self.view.sort_by_key(|&i| files[i].modified),
            Sort::Chance => self.view.sort_by_cached_key(|&i| (rank(&files[i]), files[i].path().to_lowercase())),
        }
        if self.sort.1 {
            self.view.reverse();
        }
        let visible: BTreeSet<usize> = self.view.iter().copied().collect();
        self.selected.retain(|i| visible.contains(i));
    }

    fn click(&mut self, row: usize, modifiers: egui::Modifiers) {
        let index = self.view[row];
        if modifiers.shift {
            let (a, b) = (self.anchor.min(row), self.anchor.max(row).min(self.view.len() - 1));
            self.selected = self.view[a..=b].iter().copied().collect();
            return;
        }
        self.anchor = row;
        if modifiers.command {
            if !self.selected.remove(&index) {
                self.selected.insert(index);
            }
        } else {
            self.selected = BTreeSet::from([index]);
        }
    }

    fn update_preview(&mut self, context: &egui::Context) {
        let wanted = if self.selected.len() == 1 { self.selected.first().copied() } else { None };
        if self.preview_of == wanted || self.preview_busy || self.busy {
            return;
        }
        (self.preview_of, self.picture, self.picture_note) = (wanted, None, String::new());
        let Some(index) = wanted.filter(|&i| group_of(&self.files[i].name) == Group::Image) else { return };
        self.preview_busy = true;
        self.picture_note = "Açılıyor…".into();
        let (files, path, sender, context) = (self.files.clone(), self.scanned.clone(), self.sender.clone(), context.clone());
        std::thread::spawn(move || {
            let shown = Source::open(&path).ok().map(|s| salvage::preview(&files[index].read(&s, 0, PREVIEW_LIMIT), 1000));
            let (picture, note) = shown.unwrap_or((None, "Önizleme yok"));
            let picture = picture.map(|p| {
                let p = p.to_rgba8();
                egui::ColorImage::from_rgba_unmultiplied([p.width() as usize, p.height() as usize], &p)
            });
            let _ = sender.send(Message::Preview(index, picture, note));
            context.request_repaint();
        });
    }

    fn choose_folder(&mut self, title: &str, source: &str) -> Option<PathBuf> {
        let folder = rfd::FileDialog::new().set_title(title).pick_folder()?;
        match disks::check_destination(source, &folder) {
            Ok(()) => Some(folder),
            Err(e) => {
                self.error = Some(e.to_string());
                None
            }
        }
    }

    fn picked(&self) -> Vec<DeletedFile> {
        self.selected.iter().map(|&i| self.files[i].clone()).collect()
    }

    fn save(&mut self, context: &egui::Context) {
        let path = self.scanned.clone();
        let Some(folder) = self.choose_folder("Dosyaların kaydedileceği klasör", &path) else { return };
        let files = self.picked();
        self.run(context, "Dosyalar kaydediliyor…", move |r| {
            let done = Source::open(&path).and_then(|s| {
                recover::recover(&s, &files, &folder, &|d, t| r.share("Dosyalar kaydediliyor…", d, t), &|| r.stopped())
            });
            Message::Saved(folder, done)
        });
    }

    fn play(&mut self, context: &egui::Context) {
        let folder = std::env::temp_dir().join(format!("ege-onizleme-{}", std::process::id()));
        let path = self.scanned.clone();
        if disks::check_destination(&path, &folder).is_err() {
            self.error = Some("Bu disk, bilgisayarın geçici dosyaları da yazdığı disk. Üzerine yazmamak için dosyayı önce başka bir diske kaydedip oradan açın.".into());
            return;
        }
        self.temp = Some(folder.clone());
        let files = self.picked();
        self.run(context, "Dosya açılıyor…", move |r| {
            Message::Played(Source::open(&path).and_then(|s| recover::recover(&s, &files, &folder, &|_, _| {}, &|| r.stopped())))
        });
    }

    fn scan(&mut self, context: &egui::Context) {
        let path = self.choices[self.chosen].path.clone();
        (self.files, self.view, self.selected) = (Arc::default(), vec![], BTreeSet::new());
        self.run(context, "Taranıyor…", move |r| {
            let watch = Watch {
                progress: &|found| r.progress(|| format!("Taranıyor. Bulunan silinmiş dosya: {found}"), None),
                stopped: &|| r.stopped(),
            };
            let result = Source::open(&path).and_then(|s| fs::scan(&s, &watch));
            Message::Scanned(path, result)
        });
    }

    fn deep(&mut self, context: &egui::Context) {
        let path = self.choices[self.chosen].path.clone();
        if photorec::find().is_none() {
            self.error = Some(format!("Derin tarama PhotoRec ile yapılır. cgsecurity.org adresindeki TestDisk/PhotoRec paketini şu klasöre açın: {}", photorec::tools_folder().display()));
            return;
        }
        let Some(folder) = self.choose_folder("Bulunan dosyaların kaydedileceği boş klasör", &path) else { return };
        self.run(context, "Derin tarama sürüyor…", move |r| {
            let found = photorec::deep_scan(&path, &folder, &|n| r.progress(|| format!("Derin tarama sürüyor. Bulunan dosya: {n}"), None), &|| r.stopped());
            let judged = found.and_then(|f| recover::assess_files(&f, &folder, &|d, t| r.share("Bulunan dosyalar denetleniyor…", d, t), &|| false));
            Message::Saved(folder, judged)
        });
    }

    fn copy(&mut self, context: &egui::Context) {
        let path = self.choices[self.chosen].path.clone();
        let Some(image) = rfd::FileDialog::new().set_title("Kopyanın kaydedileceği dosya").set_file_name("disk.img").save_file() else { return };
        self.run(context, "Diskin kopyası alınıyor…", move |r| {
            let state = Source::open(&path).and_then(|s| imaging::create(&s, &image, &|d, t| r.share("Diskin kopyası alınıyor…", d, t), &|| r.stopped()));
            Message::Copied(image, state)
        });
    }

    fn top(&mut self, ui: &mut egui::Ui) {
        let context = ui.ctx().clone();
        ui.add_enabled_ui(!self.busy, |ui| {
            ui.horizontal(|ui| {
                let label = self.choices.get(self.chosen).map_or("Disk bulunamadı".to_string(), |c| c.label.trim().to_string());
                egui::ComboBox::from_id_salt("kaynak").width(ui.available_width() - 190.0).selected_text(label).show_ui(ui, |ui| {
                    for (i, c) in self.choices.iter().enumerate() {
                        ui.selectable_value(&mut self.chosen, i, &c.label);
                    }
                });
                if ui.button("Yenile").clicked() {
                    self.load_disks(&context);
                }
                if ui.button("Disk kopyası aç…").clicked()
                    && let Some(path) = rfd::FileDialog::new().add_filter("Disk kopyası", &["img", "dd", "raw", "bin", "vhd"]).add_filter("Tüm dosyalar", &["*"]).pick_file()
                {
                    self.add_image(&path);
                }
            });
            if let Some(c) = self.choices.get(self.chosen) {
                if is_device(&c.path) && !self.admin {
                    ui.colored_label(ui.visuals().warn_fg_color, "Diskleri taramak için yönetici izni gerekir.");
                }
                if !c.health.is_empty() && c.health != "Healthy" {
                    ui.colored_label(ui.visuals().error_fg_color, "Bu disk arıza belirtisi veriyor. Önce kopyasını alın, taramayı kopyada yapın.");
                }
                if c.ssd {
                    ui.label("Bu bir SSD. Kalıcı silinen dosyaların içeriği çoğunlukla kısa sürede temizlenir, kurtarma şansı düşüktür.");
                }
            }
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.choices.is_empty(), |ui| {
                    if ui.button("Hızlı tara").clicked() {
                        self.scan(&context);
                    }
                    if ui.button("Derin tara…").clicked() {
                        self.deep(&context);
                    }
                    if ui.button("Diskin kopyasını al…").clicked() {
                        self.copy(&context);
                    }
                });
                if !self.admin && ui.button("Yönetici olarak yeniden başlat").clicked() && windows::restart_as_admin() {
                    context.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        ui.horizontal(|ui| {
            let mut changed = ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Ad veya klasörde ara").desired_width(280.0)).changed();
            egui::ComboBox::from_id_salt("tür").selected_text(self.group.map_or("Tüm türler", Group::label)).show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut self.group, None, "Tüm türler").changed();
                for g in Group::ALL {
                    changed |= ui.selectable_value(&mut self.group, Some(g), g.label()).changed();
                }
            });
            egui::ComboBox::from_id_salt("durum").width(190.0).selected_text(self.chance.map_or("Tüm durumlar", Chance::label)).show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut self.chance, None, "Tüm durumlar").changed();
                for c in Chance::ALL {
                    changed |= ui.selectable_value(&mut self.chance, Some(c), c.label()).changed();
                }
            });
            if ui.button("Tümünü seç").clicked() {
                self.selected = self.view.iter().copied().collect();
            }
            if changed {
                self.refresh();
            }
        });
    }

    fn bottom(&mut self, ui: &mut egui::Ui) {
        let context = ui.ctx().clone();
        if self.busy {
            ui.horizontal(|ui| {
                match self.part {
                    Some(part) => { ui.add(egui::ProgressBar::new(part).desired_width(ui.available_width() - 80.0).show_percentage()); }
                    None => { ui.spinner(); }
                }
                let stopping = self.stop.load(Ordering::Relaxed);
                if ui.add_enabled(!stopping, egui::Button::new("Durdur")).clicked() {
                    self.stop.store(true, Ordering::Relaxed);
                    self.message = "Durduruluyor…".into();
                }
            });
        }
        ui.horizontal(|ui| {
            let text = if self.selected.is_empty() { "Seçilenleri kaydet…".into() } else { format!("Seçilen {} dosyayı kaydet…", self.selected.len()) };
            if ui.add_enabled(!self.busy && !self.selected.is_empty(), egui::Button::new(text)).clicked() {
                self.save(&context);
            }
            ui.add(egui::Label::new(&self.message).wrap());
        });
    }

    fn side(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(ui.available_width());
        let context = ui.ctx().clone();
        let Some(index) = self.selected.first().copied().filter(|_| self.selected.len() == 1) else {
            ui.weak(if self.selected.is_empty() { "Bir dosya seçin".to_string() } else { format!("{} dosya seçildi", self.selected.len()) });
            return;
        };
        let file = &self.files[index];
        ui.strong(&file.name);
        if !file.reason.is_empty() {
            ui.label(&file.reason);
        }
        let group = group_of(&file.name);
        if group != Group::Other && ui.add_enabled(!self.busy, egui::Button::new("Aç / oynat")).clicked() {
            self.play(&context);
        }
        if let Some(picture) = &self.picture {
            ui.add(egui::Image::new(picture).max_size(ui.available_size() - egui::vec2(0.0, 24.0)).maintain_aspect_ratio(true));
        }
        ui.weak(match group {
            Group::Image => self.picture_note.as_str(),
            Group::Video | Group::Audio => "İzlemek veya dinlemek için düğmeye basın",
            Group::Other => "Bu dosya türünde önizleme yok",
        });
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let (mut clicked, mut sort) = (None, None);
        let columns = [("Ad", Sort::Name), ("Durum", Sort::Chance), ("Klasör", Sort::Folder), ("Boyut", Sort::Size), ("Değiştirilme", Sort::Date)];
        TableBuilder::new(ui)
            .striped(true)
            .sense(egui::Sense::click())
            .auto_shrink(false)
            .column(Column::initial(220.0).clip(true).resizable(true))
            .column(Column::initial(165.0).clip(true).resizable(true))
            .column(Column::initial(200.0).clip(true).resizable(true))
            .column(Column::initial(75.0).clip(true).resizable(true))
            .column(Column::remainder().clip(true))
            .header(22.0, |mut row| {
                for (title, key) in columns {
                    row.col(|ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui.add(egui::Button::new(RichText::new(title).strong()).frame(false)).clicked() {
                                sort = Some(key);
                            }
                            if self.sort.0 == key {
                                // Only the monospace font has these arrows.
                                ui.label(RichText::new(if self.sort.1 { "▼" } else { "▲" }).monospace().size(9.0));
                            }
                        });
                    });
                }
            })
            .body(|body| {
                body.rows(20.0, self.view.len(), |mut row| {
                    let number = row.index();
                    let (index, file) = (self.view[number], &self.files[self.view[number]]);
                    row.set_selected(self.selected.contains(&index));
                    let cell = |ui: &mut egui::Ui, text: RichText| { ui.add(egui::Label::new(text).selectable(false).truncate()); };
                    row.col(|ui| cell(ui, RichText::new(&file.name)));
                    row.col(|ui| cell(ui, RichText::new(file.chance.label()).color(color(file.chance, ui.visuals().dark_mode))));
                    row.col(|ui| cell(ui, RichText::new(&file.folder)));
                    row.col(|ui| cell(ui, RichText::new(human(file.size))));
                    row.col(|ui| cell(ui, RichText::new(local_date(file.modified))));
                    let response = row.response();
                    if response.clicked() {
                        clicked = Some((number, response.ctx.input(|i| i.modifiers)));
                    }
                });
            });
        if let Some((row, modifiers)) = clicked {
            self.click(row, modifiers);
        }
        if let Some(key) = sort {
            self.sort = (key, self.sort.0 == key && !self.sort.1);
            self.refresh();
        }
    }
}

fn color(chance: Chance, dark: bool) -> Color32 {
    let (light_theme, dark_theme) = match chance {
        Chance::Likely => ((20, 120, 60), (110, 210, 140)),
        Chance::Partial => ((150, 85, 0), (240, 180, 90)),
        Chance::Overwritten => ((175, 35, 30), (245, 130, 120)),
        Chance::Erased | Chance::Unrated => ((95, 95, 95), (170, 170, 170)),
    };
    let (r, g, b) = if dark { dark_theme } else { light_theme };
    Color32::from_rgb(r, g, b)
}

fn summary(results: &[Recovered]) -> String {
    let mut counts = std::collections::BTreeMap::new();
    for r in results {
        *counts.entry(r.outcome).or_insert(0) += 1;
    }
    counts.iter().map(|(o, n)| format!("{}: {n}", o.label())).collect::<Vec<_>>().join(", ")
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let context = ui.ctx().clone();
        self.receive(&context);
        egui::Panel::top("üst").show(ui, |ui| {
            ui.add_space(6.0);
            self.top(ui);
            ui.add_space(6.0);
        });
        egui::Panel::bottom("alt").show(ui, |ui| {
            ui.add_space(6.0);
            self.bottom(ui);
            ui.add_space(6.0);
        });
        egui::Panel::right("önizleme").default_size(300.0).show(ui, |ui| self.side(ui));
        egui::CentralPanel::default().show(ui, |ui| self.table(ui));
        self.update_preview(&context);
        if let Some(text) = self.error.clone() {
            let closed = egui::Modal::new(egui::Id::unique("hata")).show(&context, |ui| {
                ui.set_max_width(420.0);
                ui.label(text);
                ui.add_space(8.0);
                ui.button("Tamam").clicked()
            });
            if closed.inner || closed.should_close() {
                self.error = None;
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(folder) = &self.temp {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1120.0, 700.0]).with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("Ege Recovery", options, Box::new(|c| Ok(Box::new(App::new(&c.egui_ctx)))))
}
