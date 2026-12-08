//! Terminal I/O: credential prompts + a repainted chat list.
//!
//! Deliberately dependency-free (no ratatui): ANSI + Win32 console mode is all it needs.



/// Return the current time in the operating system timezone.
pub fn clock() -> String {
    crate::clock::now_clock()
}

