//! Recognises a double click from the single clicks the tray reports where it
//! has no double click event of its own: Windows reports one, macOS reports
//! the two clicks separately.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How close together two clicks must be to count as a double click. macOS
/// defaults to half a second between them.
const WINDOW: Duration = Duration::from_millis(500);

/// The click that would complete a double click, if the next one comes in
/// time.
static PENDING: Mutex<Option<Instant>> = Mutex::new(None);

/// Records a left click on the tray icon and reports whether it completed a
/// double click.
pub fn left_click() -> bool {
    let mut pending = PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    // A click only starts a double click unless it finishes one.
    let double = pending.is_some_and(|at| now.duration_since(at) <= WINDOW);
    *pending = (!double).then_some(now);
    double
}

/// Forgets the left click a double click was starting from, because a click
/// of another button came in between.
pub fn other_click() {
    *PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::{left_click, other_click};

    // The pending click is global, so every case sits in one test.
    #[test]
    fn only_two_left_clicks_in_quick_succession_are_a_double_click() {
        // The first click starts a pair, the second finishes it and the third
        // starts the next one.
        assert!(!left_click());
        assert!(left_click());
        assert!(!left_click());

        // A click of another button ends the pair.
        other_click();
        assert!(!left_click());
        other_click();
        assert!(!left_click());
    }
}
