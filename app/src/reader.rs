//! Screen readers for the small windows. eframe connects them to the main window only.
// shortcut: goes away once eframe calls `init_accesskit` for every window.
use crate::win;
#[cfg(target_os = "macos")]
use accesskit_macos::SubclassingAdapter;
#[cfg(windows)]
use accesskit_windows::{HWND, SubclassingAdapter};
use eframe::egui::{
    Context, Event, FullOutput, Plugin, RawInput, ViewportId,
    accesskit::{ActionHandler, ActionRequest, ActivationHandler, TreeUpdate},
};
use std::{cell::RefCell, collections::HashMap, sync::Mutex};

thread_local! {
    /// Windows belong to one thread, and so do these. A closed window's adapter waits here for the next one.
    static ADAPTERS: RefCell<HashMap<ViewportId, SubclassingAdapter>> = RefCell::default();
}
/// What a screen reader asked for, from any thread, until the window's next frame.
static ASKED: Mutex<Vec<(ViewportId, ActionRequest)>> = Mutex::new(Vec::new());

/// Call while the window has not been visible yet.
pub fn connect(ctx: &Context, id: ViewportId, hwnd: win::HWND) {
    let to = Window(ctx.clone(), id);
    let old = ADAPTERS.with_borrow_mut(|a| a.remove(&id));
    drop(old);
    #[cfg(windows)]
    let new = SubclassingAdapter::new(HWND(hwnd), to.clone(), to);
    // It keeps the view inside the window until the next one comes.
    #[cfg(target_os = "macos")]
    let new = unsafe { SubclassingAdapter::for_window(hwnd, to.clone(), to) };
    ADAPTERS.with_borrow_mut(|a| a.insert(id, new));
}

#[derive(Clone)]
struct Window(Context, ViewportId);

impl ActivationHandler for Window {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.enable_accesskit();
        self.0.request_repaint_of(self.1);
        None
    }
}

impl ActionHandler for Window {
    fn do_action(&mut self, r: ActionRequest) {
        ASKED.lock().unwrap().push((self.1, r));
        self.0.request_repaint_of(self.1);
    }
}

/// Carries requests into egui and the window's content out of it.
#[derive(Default)]
pub struct Reader(ViewportId);

impl Plugin for Reader {
    fn debug_name(&self) -> &'static str {
        "reader"
    }

    fn input_hook(&mut self, _: &Context, input: &mut RawInput) {
        self.0 = input.viewport_id;
        // Windows tells the adapter itself which window has the keyboard.
        #[cfg(target_os = "macos")]
        if let Some(news) = ADAPTERS.with_borrow_mut(|a| a.get_mut(&self.0)?.update_view_focus_state(input.focused)) {
            news.raise();
        }
        let mine = ASKED.lock().unwrap().extract_if(.., |(id, _)| *id == self.0).map(|(_, r)| r).collect::<Vec<_>>();
        input.events.extend(mine.into_iter().map(Event::AccessKitActionRequest));
    }

    fn output_hook(&mut self, _: &Context, out: &mut FullOutput) {
        let Some(tree) = &out.platform_output.accesskit_update else { return };
        let news = ADAPTERS.with_borrow_mut(|a| a.get_mut(&self.0)?.update_if_active(|| tree.clone()));
        // Outside the borrow: this may come straight back with a question.
        if let Some(news) = news {
            news.raise();
        }
    }
}
