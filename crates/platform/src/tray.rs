//! The notification area icon of the resident Hay (Windows: `windows/tray.rs`): what it can
//! ask of Hay.

/// What the icon or its menu asks for; queued for the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// Open a new window
    Open,
    /// Switch "Open folders in Hay" (the setting) on or off
    ToggleTakeover,
    /// Quit Hay
    Quit,
    /// Show the update that was found (its notes and Download)
    Update,
}
