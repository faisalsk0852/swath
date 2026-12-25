//! The menus at the top of a Mac's screen. What their entries do is in shell.rs, see `Shell::chosen`.
use crate::{main_window::Act, words::here};
use tray_icon::menu::{
    Menu, MenuEvent, MenuItem, PredefinedMenuItem, Result, Submenu,
    accelerator::{Accelerator, Code, Modifiers},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    About,
    Updates,
    Settings,
    Quit,
    Add,
    Close,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    /// To the download whose row has the keyboard.
    Do(Act),
    PauseAll,
    Clear,
    Minimise,
    Zoom,
    Problem,
    Idea,
}

impl Entry {
    /// What the Mac calls it when a dialog of its own has the keyboard.
    pub fn edits(self) -> Option<&'static str> {
        Some(match self {
            Entry::Undo => "undo:",
            Entry::Redo => "redo:",
            Entry::Cut => "cut:",
            Entry::Copy => "copy:",
            Entry::Paste => "paste:",
            Entry::SelectAll => "selectAll:",
            _ => return None,
        })
    }
}

/// How an entry is at this moment: whether it can do anything, and its name where that changes.
pub type State = (bool, Option<&'static str>);

pub struct MenuBar {
    /// Without it the menus would go away.
    _menu: Menu,
    items: Vec<(Entry, MenuItem, State)>,
}

impl MenuBar {
    /// After the tray icon, whose menu tells the same handler. `chosen` runs on the main thread.
    pub fn new(chosen: impl Fn(Entry) + Send + Sync + 'static) -> Result<Self> {
        const CMD: Modifiers = Modifiers::META;
        const NONE: Modifiers = Modifiers::empty();
        let mut items = vec![];
        let mut item = |entry, name: &str, keys: Option<(Modifiers, Code)>| {
            let i = MenuItem::new(name, true, keys.map(|(with, key)| Accelerator::new(with, key)));
            items.push((entry, i.clone(), (true, None)));
            i
        };
        let line = PredefinedMenuItem::separator;
        let swath = Submenu::with_items("Swath", true, &[
            &item(Entry::About, "About Swath", None),
            &item(Entry::Updates, "Check for Updates…", None),
            &line(),
            &item(Entry::Settings, "Settings…", Some((CMD, Code::Comma))),
            &line(),
            &PredefinedMenuItem::hide(Some("Hide Swath")),
            &PredefinedMenuItem::hide_others(Some("Hide Others")),
            &PredefinedMenuItem::show_all(Some("Show All")),
            &line(),
            &item(Entry::Quit, "Quit Swath", Some((CMD, Code::KeyQ))),
        ])?;
        let file = Submenu::with_items("File", true, &[
            &item(Entry::Add, here("Add a link"), Some((CMD, Code::KeyN))),
            &line(),
            &item(Entry::Close, "Close Window", Some((CMD, Code::KeyW))),
        ])?;
        // Not the entries that the library has for these: they ask the view of winit, which does not answer, and
        // the keys would be lost for the text fields of egui.
        let edit = Submenu::with_items("Edit", true, &[
            &item(Entry::Undo, "Undo", Some((CMD, Code::KeyZ))),
            &item(Entry::Redo, "Redo", Some((CMD | Modifiers::SHIFT, Code::KeyZ))),
            &line(),
            &item(Entry::Cut, "Cut", Some((CMD, Code::KeyX))),
            &item(Entry::Copy, "Copy", Some((CMD, Code::KeyC))),
            &item(Entry::Paste, "Paste", Some((CMD, Code::KeyV))),
            &item(Entry::SelectAll, "Select All", Some((CMD, Code::KeyA))),
            &line(),
            &item(Entry::Find, "Find", Some((CMD, Code::KeyF))),
        ])?;
        let downloads = Submenu::with_items("Downloads", true, &[
            &item(Entry::Do(Act::Pause), "Pause", Some((NONE, Code::Space))),
            &item(Entry::Do(Act::First), "Download This First", None),
            &line(),
            &item(Entry::Do(Act::Show), here("Show in folder"), Some((CMD, Code::Enter))),
            // The same keys as Copy above, which comes first and does the same on a row.
            &item(Entry::Do(Act::Copy), "Copy Link", Some((CMD, Code::KeyC))),
            &line(),
            &item(Entry::Do(Act::Remove), "Remove from List", Some((NONE, Code::Backspace))),
            &item(Entry::Do(Act::Trash), here("Delete file"), Some((CMD | Modifiers::ALT, Code::Backspace))),
            &line(),
            &item(Entry::PauseAll, here("Pause all"), None),
            &item(Entry::Clear, "Clear List", None),
        ])?;
        let window = Submenu::with_items("Window", true, &[
            &item(Entry::Minimise, "Minimise", Some((CMD, Code::KeyM))),
            &item(Entry::Zoom, "Zoom", None),
        ])?;
        let help = Submenu::with_items("Help", true, &[
            &item(Entry::Problem, "Report a Problem…", None),
            &item(Entry::Idea, "Suggest an Idea…", None),
        ])?;
        let menu = Menu::with_items(&[&swath, &file, &edit, &downloads, &window, &help])?;
        menu.init_for_nsapp();

        let ids: Vec<_> = items.iter().map(|(entry, i, _)| (i.id().clone(), *entry)).collect();
        let tray = MenuEvent::set_event_handler(None);
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| match ids.iter().find(|i| i.0 == e.id) {
            Some((_, entry)) => chosen(*entry),
            None => tray.iter().for_each(|tell| tell(e.clone())),
        })));
        Ok(Self { _menu: menu, items })
    }

    /// Greys out what cannot do anything now.
    pub fn follow(&mut self, state: impl Fn(Entry) -> State) {
        for (entry, item, was) in &mut self.items {
            let is = state(*entry);
            if let Some(name) = is.1.filter(|_| is.1 != was.1) {
                item.set_text(name);
            }
            if is.0 != was.0 {
                item.set_enabled(is.0);
            }
            *was = is;
        }
    }
}
