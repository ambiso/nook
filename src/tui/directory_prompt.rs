//! The selector's prompt for an instance's entry directory.

use super::{
    Choice,
    completion::{Completer, Connect, Control},
};
use crate::{
    Profile, Result,
    entry_directory::{self, Preview},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Widget, Wrap},
};
use std::path::PathBuf;

/// What a key did to the prompt as a whole.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Stay,
    Save,
    Cancel,
}

/// Edits an instance's entry directory. Completion and previews only help
/// typing; Enter saves the value exactly as typed, even when it is invalid.
pub(super) struct DirectoryPrompt {
    pub(super) choice: Choice,
    pub(super) input: String,
    guest_home: PathBuf,
    host_home: Option<PathBuf>,
    /// The host-path rewrite Tab would take, updated when the input changes.
    pub(super) rewrite: Option<String>,
    /// Tab completion inside the guest (`completion.rs`).
    pub(super) completion: Completer,
    /// Kept until closing: why the saved value could not be read.
    warning: Option<String>,
    pub(super) error: Option<String>,
}

impl DirectoryPrompt {
    pub(super) fn open(
        profile: &Profile,
        choice: &Choice,
        connect: Connect,
        control: Control,
    ) -> Result<Self> {
        // An unreadable value, such as one that is not UTF-8, must not lock
        // the owner out of the prompt that replaces it.
        let (current, warning) = match profile.entry_directory(&choice.instance) {
            Ok(current) => (current, None),
            Err(error) => (
                None,
                Some(format!(
                    "Cannot read the saved entry directory ({error}); saving replaces it."
                )),
            ),
        };
        let mut prompt = Self::new(
            choice.clone(),
            current.unwrap_or_else(|| "~".into()),
            PathBuf::from(profile.get("home")?),
            profile.persistent_home(&choice.instance)?,
            connect,
            control,
        );
        prompt.warning = warning;
        prompt.completion.enabled = profile.flag(nook::directory_completion::PROFILE_FLAG);
        Ok(prompt)
    }

    pub(super) fn new(
        choice: Choice,
        input: String,
        guest_home: PathBuf,
        host_home: Option<PathBuf>,
        connect: Connect,
        control: Control,
    ) -> Self {
        let mut prompt = Self {
            choice,
            input,
            completion: Completer::new(guest_home.clone(), connect, control),
            guest_home,
            host_home,
            rewrite: None,
            warning: None,
            error: None,
        };
        prompt.edited();
        prompt
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Outcome {
        let confirming = self.completion.take_confirmation();
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc if self.completion.menu.is_some() => {
                if self.completion.close_menu(&mut self.input) {
                    self.refresh();
                }
            }
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter if self.completion.browsing() => {
                self.completion.accept();
                self.refresh();
            }
            KeyCode::Enter => return Outcome::Save,
            KeyCode::Tab => self.tab(),
            KeyCode::Down => self.step(1),
            KeyCode::BackTab | KeyCode::Up => self.step(-1),
            KeyCode::Backspace => {
                self.input.pop();
                self.edited();
            }
            KeyCode::Char('u') if control => {
                self.input.clear();
                self.edited();
            }
            KeyCode::Char('r') if control => self.completion.restart(confirming),
            KeyCode::Char(character) if plain => self.type_character(character),
            _ => (),
        }
        Outcome::Stay
    }

    pub(super) fn type_character(&mut self, character: char) {
        if self.completion.steps_over(character, &self.input) {
            self.refresh();
            return;
        }
        self.input.push(character);
        self.edited();
    }

    /// Tab: move through the menu, take a host-path rewrite, or ask the guest
    /// for the directories that complete the input.
    pub(super) fn tab(&mut self) {
        if self.completion.busy() {
            return;
        }
        if self.completion.menu.is_none()
            && let Some(rewrite) = self.rewrite.take()
        {
            self.input = rewrite;
            self.edited();
            return;
        }
        if self.completion.complete(&mut self.input) {
            self.refresh();
        }
    }

    fn step(&mut self, step: isize) {
        if self.completion.step(&mut self.input, step) {
            self.refresh();
        }
    }

    /// Take what the guest answered once it arrives; called every frame.
    pub(super) fn poll(&mut self) {
        if self.completion.poll(&mut self.input) {
            self.refresh();
        }
    }

    /// The input changed by hand.
    fn edited(&mut self) {
        self.completion.edited(&self.input);
        self.refresh();
    }

    /// The input changed: work out the host-path rewrite once rather than on
    /// every redraw.
    fn refresh(&mut self) {
        self.error = None;
        self.rewrite =
            entry_directory::host_path_as_home_relative(self.host_home.as_deref(), &self.input);
    }

    /// The host-path rewrite Tab would take, shown on its own line below the
    /// input, where a long pasted path cannot push it around.
    pub(super) fn hint(&self) -> Option<String> {
        if self.completion.menu.is_some() {
            return None;
        }
        self.rewrite
            .as_ref()
            .map(|rewrite| format!("As a guest path: {rewrite}"))
    }

    fn status(&self) -> Option<Line<'_>> {
        if let Some(error) = &self.error {
            return Some(Line::styled(error.as_str(), Style::new().fg(Color::Red)));
        }
        self.completion.status(&self.choice.instance).or_else(|| {
            self.warning
                .as_deref()
                .map(|text| Line::styled(text, Style::new().fg(Color::Yellow)))
        })
    }

    fn keys(&self) -> &'static str {
        if self.completion.menu.is_none() && self.rewrite.is_some() {
            return "Tab: use guest path   Enter: save   Esc: cancel   Ctrl+U: clear";
        }
        self.completion.keys()
    }

    /// Draw the prompt as a popup centred in `area`, titled `title`.
    pub(super) fn render(&self, title: String, area: Rect, buffer: &mut Buffer) {
        // Host paths are long; prefer width and let them wrap.
        let width = area.width.saturating_sub(4).min(100);
        let body = self.body();
        // Fit the menu and the key line; borders take two rows, wrapping
        // maybe a few more.
        let wanted = u16::try_from(body.len() + 5).unwrap_or(u16::MAX);
        let height = area.height.min(wanted);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        Clear.render(popup, buffer);
        let block = Block::bordered().title(title);
        let inner = block.inner(popup);
        block.render(popup, buffer);
        // The key line keeps the last row: text above it, the guest's
        // included, wraps and is cut within its own rows and can never
        // take the keys' place.
        let Some(above) = inner.height.checked_sub(1) else {
            return;
        };
        let (body_area, keys_area) = (
            Rect {
                height: above,
                ..inner
            },
            Rect {
                y: inner.y + above,
                height: 1,
                ..inner
            },
        );
        Paragraph::new(body)
            .wrap(Wrap { trim: false })
            .render(body_area, buffer);
        Paragraph::new(self.key_line()).render(keys_area, buffer);
    }

    /// Everything above the key line.
    fn body(&self) -> Vec<Line<'_>> {
        let dim = Style::new().add_modifier(Modifier::DIM);
        let warning = Style::new().fg(Color::Yellow);
        let input = Line::from(vec![
            Span::raw("Directory: "),
            Span::raw(self.input.as_str()),
            Span::styled("_", Style::new().add_modifier(Modifier::SLOW_BLINK)),
        ]);
        let mut lines = vec![input];
        match self.completion.menu_lines() {
            Some(menu) => lines.extend(menu),
            None => lines.push(
                self.hint()
                    .map_or_else(|| Line::raw(""), |hint| Line::styled(hint, dim)),
            ),
        }
        match entry_directory::preview(&self.guest_home, self.host_home.as_deref(), &self.input) {
            Preview::Unset { guest } => {
                lines.push(Line::raw(format!("guest: {}", guest.display())));
                lines.push(Line::styled(
                    "Empty: remove the setting; entries start in the home.",
                    dim,
                ));
            }
            Preview::Invalid { reason } => {
                lines.push(Line::styled(format!("⚠ {reason}"), warning));
                lines.push(Line::styled(
                    "It will be saved as typed, but entries start in the home.",
                    warning,
                ));
            }
            Preview::Valid { guest, host } => {
                lines.push(Line::raw(format!("guest: {}", guest.display())));
                lines.push(match host {
                    Some(host) => Line::raw(format!("host:  {}", host.display())),
                    None => Line::styled("host:  (only inside the guest)", dim),
                });
                lines.push(Line::styled(
                    "Checked when entering; a missing directory starts in the home.",
                    dim,
                ));
            }
        }
        lines.push(Line::raw(""));
        lines.push(self.status().unwrap_or_else(|| Line::raw("")));
        lines
    }

    /// The key line, drawn in a row of its own below everything else.
    fn key_line(&self) -> Line<'_> {
        Line::styled(self.keys(), Style::new().add_modifier(Modifier::DIM))
    }

    /// Everything the prompt shows, the key line last, as the tests read it.
    #[cfg(test)]
    pub(super) fn lines(&self) -> Vec<Line<'_>> {
        let mut lines = self.body();
        lines.push(self.key_line());
        lines
    }

    pub(super) fn save(&self, profile: &Profile) -> Result<String> {
        let target = format!("{}/{}", profile.get("name")?, self.choice.instance);
        let value = (!self.input.is_empty()).then_some(self.input.as_str());
        profile.set_entry_directory(&self.choice.instance, value)?;
        Ok(match value {
            None => format!("{target} starts in its home again"),
            Some(value) => match entry_directory::resolve(&self.guest_home, value) {
                Ok(_) => format!("{target} starts in {value}"),
                Err(reason) => {
                    format!("Saved {value} for {target}, but it is ignored: {reason}")
                }
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::completion::Unavailable;
    use super::*;
    use crate::InstanceState;
    use std::{collections::BTreeMap, fs, path::Path};

    fn prompt(host_home: Option<&Path>, input: &str) -> DirectoryPrompt {
        DirectoryPrompt::new(
            Choice {
                profile: 0,
                instance: "n-test".into(),
                state: InstanceState::default(),
            },
            input.into(),
            PathBuf::from("/home/test"),
            host_home.map(Path::to_path_buf),
            turned_off(),
            no_control(),
        )
    }

    /// A sandbox without directory completion.
    fn turned_off() -> Connect {
        Box::new(|| Box::new(|| Some(Err(Unavailable::Failed("turned off".into())))))
    }

    fn no_control() -> Control {
        Box::new(|_| panic!("this test starts nothing"))
    }

    fn text(prompt: &DirectoryPrompt) -> String {
        prompt
            .lines()
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(prompt: &mut DirectoryPrompt, code: KeyCode) -> Outcome {
        prompt.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(prompt: &mut DirectoryPrompt, text: &str) {
        for character in text.chars() {
            press(prompt, KeyCode::Char(character));
        }
    }

    fn profile(state: &Path) -> Profile {
        Profile {
            dir: PathBuf::new(),
            values: BTreeMap::from([
                ("state".into(), state.to_string_lossy().into_owned()),
                ("home".into(), "/home/test".into()),
                ("name".into(), "dev".into()),
                ("supervisorContract".into(), "2".into()),
                ("persistent".into(), "1".into()),
            ]),
            mounts: Vec::new(),
            host_environment: Vec::new(),
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            pasta: Vec::new(),
        }
    }

    #[test]
    fn typing_edits_and_enter_saves_the_value_as_typed() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path());
        let mut prompt = prompt(None, "~");
        type_text(&mut prompt, "/nixos");
        assert_eq!(prompt.input, "~/nixos");
        press(&mut prompt, KeyCode::Backspace);
        assert_eq!(prompt.input, "~/nixo");
        prompt.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(prompt.input, "");
        type_text(&mut prompt, "~root");
        assert_eq!(press(&mut prompt, KeyCode::Enter), Outcome::Save);
        let saved = prompt.save(&profile).unwrap();
        assert!(saved.contains("ignored"), "{saved}");
        assert_eq!(
            fs::read_to_string(directory.path().join("instances/n-test/entry-directory")).unwrap(),
            "~root\n"
        );
        assert_eq!(press(&mut prompt, KeyCode::Esc), Outcome::Cancel);
    }

    #[test]
    fn an_unreadable_saved_value_still_opens_the_prompt_that_replaces_it() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path());
        let file = directory.path().join("instances/n-test/entry-directory");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Latin-1 é: not UTF-8.
        fs::write(&file, b"~/caf\xe9\n").unwrap();
        let mut prompt = DirectoryPrompt::open(
            &profile,
            &prompt(None, "").choice,
            turned_off(),
            no_control(),
        )
        .unwrap();
        assert_eq!(prompt.input, "~");
        assert!(text(&prompt).contains("Cannot read the saved entry directory"));
        // The warning stays while typing.
        type_text(&mut prompt, "/src");
        assert!(text(&prompt).contains("saving replaces it"));
        prompt.save(&profile).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "~/src\n");
    }

    #[test]
    fn a_pasted_host_path_is_offered_and_taken_with_tab() {
        let directory = tempfile::tempdir().unwrap();
        let host_home = directory.path().join("home");
        fs::create_dir_all(host_home.join("nixos")).unwrap();
        let mut prompt = prompt(Some(&host_home), &format!("{}/nixos", host_home.display()));
        assert_eq!(prompt.hint().as_deref(), Some("As a guest path: ~/nixos"));
        press(&mut prompt, KeyCode::Tab);
        assert_eq!(prompt.input, "~/nixos");
        assert!(prompt.hint().is_none());
        // Without a rewrite, Tab asks the guest, which says why it cannot.
        press(&mut prompt, KeyCode::Tab);
        assert_eq!(prompt.input, "~/nixos");
        assert!(text(&prompt).contains("turned off"));
    }

    fn key_line(prompt: &DirectoryPrompt) -> String {
        prompt.lines().last().unwrap().to_string()
    }

    #[test]
    fn the_key_line_offers_tab_only_for_what_it_does() {
        let directory = tempfile::tempdir().unwrap();
        let mut profile = profile(directory.path());
        let choice = prompt(None, "").choice;
        // Without the option, Tab completes nothing: the keys are as before.
        let off = DirectoryPrompt::open(&profile, &choice, turned_off(), no_control()).unwrap();
        assert_eq!(key_line(&off), "Enter: save   Esc: cancel   Ctrl+U: clear");
        profile
            .values
            .insert(nook::directory_completion::PROFILE_FLAG.into(), "1".into());
        let on = DirectoryPrompt::open(&profile, &choice, turned_off(), no_control()).unwrap();
        assert_eq!(
            key_line(&on),
            "Tab: complete   Enter: save   Esc: cancel   Ctrl+U: clear"
        );
        // A pending host-path rewrite is what Tab takes, with the option or
        // without it.
        let host_home = profile.persistent_home(&choice.instance).unwrap().unwrap();
        fs::create_dir_all(host_home.join("nixos")).unwrap();
        let pasted = format!("{}/nixos", host_home.display());
        let mut without = profile.clone();
        without
            .values
            .remove(nook::directory_completion::PROFILE_FLAG);
        for profile in [&without, &profile] {
            let mut rewrite =
                DirectoryPrompt::open(profile, &choice, turned_off(), no_control()).unwrap();
            rewrite.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
            type_text(&mut rewrite, &pasted);
            assert_eq!(rewrite.hint().as_deref(), Some("As a guest path: ~/nixos"));
            assert_eq!(
                key_line(&rewrite),
                "Tab: use guest path   Enter: save   Esc: cancel   Ctrl+U: clear"
            );
        }
    }

    #[test]
    fn the_host_rewrite_is_worked_out_when_the_input_changes_not_per_frame() {
        let directory = tempfile::tempdir().unwrap();
        let host_home = directory.path().join("home");
        fs::create_dir_all(host_home.join("nixos")).unwrap();
        // A symlink alias is recognized only by resolving it on the host.
        let alias = directory.path().join("alias");
        std::os::unix::fs::symlink(&host_home, &alias).unwrap();
        let mut prompt = prompt(Some(&host_home), "");
        assert!(prompt.rewrite.is_none());
        type_text(&mut prompt, &format!("{}/nixos", alias.display()));
        assert_eq!(prompt.rewrite.as_deref(), Some("~/nixos"));
        // Removing the alias does not change what drawing shows until the
        // input changes again: drawing never touches the host file system.
        fs::remove_file(&alias).unwrap();
        for _ in 0..3 {
            assert_eq!(prompt.hint().as_deref(), Some("As a guest path: ~/nixos"));
            let _ = prompt.lines();
        }
        type_text(&mut prompt, "/");
        assert!(prompt.rewrite.is_none());
    }

    #[test]
    fn preview_lines_show_both_paths_and_never_block_invalid_values() {
        let host_home = Path::new("/state/instances/n-test/home");
        let shown = text(&prompt(Some(host_home), "~/nixos"));
        assert!(shown.contains("guest: /home/test/nixos"), "{shown}");
        assert!(
            shown.contains(&format!("host:  {}/nixos", host_home.display())),
            "{shown}"
        );
        let outside = text(&prompt(Some(host_home), "/etc/nixos"));
        assert!(outside.contains("guest: /etc/nixos"), "{outside}");
        assert!(outside.contains("only inside the guest"), "{outside}");
        assert!(outside.contains("Checked when entering"), "{outside}");
        let invalid = text(&prompt(Some(host_home), "~root"));
        assert!(invalid.contains("~user"), "{invalid}");
        assert!(invalid.contains("saved as typed"), "{invalid}");
    }
}
