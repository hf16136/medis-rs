//! Native "save as" / "open" dialogs for JSON files.
//!
//! Tests cannot click through an operating-system dialog, so in test builds no dialog opens:
//! the functions return the path set with [`set_test_path`] (per thread) instead.

use std::path::PathBuf;

#[cfg(test)]
thread_local! {
    static TEST_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// What the next dialogs on this thread "return" (`None` = the user cancelled).
#[cfg(test)]
pub fn set_test_path(path: Option<PathBuf>) {
    TEST_PATH.with(|p| *p.borrow_mut() = path);
}

/// Asks where to save a JSON file. `None` when cancelled.
pub fn save_json(title: &str, file_name: &str) -> Option<PathBuf> {
    #[cfg(test)]
    {
        let _ = (title, file_name);
        TEST_PATH.with(|p| p.borrow().clone())
    }
    #[cfg(not(test))]
    {
        rfd::FileDialog::new().set_title(title).set_file_name(file_name).add_filter("JSON", &["json"]).save_file()
    }
}

/// Asks for a JSON file to open. `None` when cancelled.
pub fn open_json(title: &str) -> Option<PathBuf> {
    #[cfg(test)]
    {
        let _ = title;
        TEST_PATH.with(|p| p.borrow().clone())
    }
    #[cfg(not(test))]
    {
        rfd::FileDialog::new().set_title(title).add_filter("JSON", &["json"]).pick_file()
    }
}
