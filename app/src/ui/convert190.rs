use super::*;

#[derive(Default)]
pub(super) struct State {
    source: Option<PathBuf>,
    reference: Option<PathBuf>,
    parent: Option<PathBuf>,
    pub(super) output: Option<PathBuf>,
}

fn selected(ui: &mut Ui, path: &Option<PathBuf>) {
    let text = path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "Convert190_NotSelected".localize().into_owned());
    ui.add(egui::Label::new(text).wrap());
}

impl App {
    pub(super) fn render_convert190(&mut self, ui: &mut Ui) {
        let mut state = std::mem::take(&mut self.convert190);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(720.0));
            ui.label("Convert190_Intro".localize());
            ui.separator();
            ui.strong("Convert190_Source".localize());
            ui.horizontal(|ui| {
                if ui.button("Convert190_ModFolder".localize()).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_title("Convert190_ModFolder".localize())
                        .pick_folder()
                    {
                        state.source = Some(path);
                        state.output = None;
                    }
                }
                if ui.button("Convert190_ModArchive".localize()).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_title("Convert190_ModArchive".localize())
                        .add_filter("Archives", &["zip", "7z", "rar"])
                        .pick_file()
                    {
                        state.source = Some(path);
                        state.output = None;
                    }
                }
            });
            selected(ui, &state.source);
            ui.add_space(8.0);
            ui.strong("Convert190_Game".localize());
            ui.horizontal(|ui| {
                if ui.button("Convert190_GameFolder".localize()).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_title("Convert190_GameFolder".localize())
                        .pick_folder()
                    {
                        state.reference = Some(path);
                        state.output = None;
                    }
                }
                if ui.button("Convert190_GameImage".localize()).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_title("Convert190_GameImage".localize())
                        .pick_file()
                    {
                        state.reference = Some(path);
                        state.output = None;
                    }
                }
            });
            selected(ui, &state.reference);
            ui.add_space(8.0);
            ui.strong("Convert190_Output".localize());
            if ui.button("Convert190_OutputFolder".localize()).clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Convert190_OutputFolder".localize())
                    .pick_folder()
                {
                    state.parent = Some(path);
                    state.output = None;
                }
            }
            selected(ui, &state.parent);
            ui.add_space(8.0);
            ui.label("Convert190_Limits".localize());
            ui.add_space(8.0);
            let ready = state.source.is_some()
                && state.reference.is_some()
                && state.parent.is_some()
                && !self.busy.get();
            if ui
                .add_enabled(ready, egui::Button::new("Convert190_Start".localize()))
                .clicked()
            {
                if let (Some(source), Some(reference), Some(parent)) =
                    (&state.source, &state.reference, &state.parent)
                {
                    let (source, reference, parent) =
                        (source.clone(), reference.clone(), parent.clone());
                    let sender = self.channel.0.clone();
                    let error_context = "Convert190_Error".localize().into_owned();
                    self.busy.set(true);
                    state.output = None;
                    thread::spawn(move || {
                        let msg = match std::panic::catch_unwind(|| {
                            swmm_core::convert190::convert(&source, &reference, &parent)
                        }) {
                            Ok(Ok(path)) => Message::Converted190(path),
                            Ok(Err(error)) => {
                                Message::Convert190Failed(error.context(error_context))
                            }
                            Err(_) => Message::Convert190Failed(
                                anyhow::anyhow!(
                                    "Conversion failed unexpectedly; see the log for details"
                                )
                                .context(error_context),
                            ),
                        };
                        let _ = sender.send(msg);
                    });
                }
            }
            if let Some(output) = &state.output {
                ui.separator();
                ui.strong("Convert190_Done".localize());
                selected(ui, &state.output);
                if ui.button("Convert190_ShowResult".localize()).clicked() {
                    let _ = open::that(output);
                }
            }
        });
        self.convert190 = state;
    }
}
