//! Desktop clipboard: Ctrl+V of images and files into the composer, and putting screenshots on
//! the clipboard (snip.rs).

use std::path::PathBuf;

/// What Ctrl+V should do with the clipboard.
pub enum Pasted {
    /// Files copied in Explorer / a file manager.
    Files(Vec<PathBuf>),
    /// A bitmap (screenshot, "Copy image" in a browser), saved as a PNG under `dir`.
    Image(PathBuf),
    /// Text, or nothing we handle: let the text box paste as usual.
    Text,
}

/// Read the clipboard. Files win, then text (a copied spreadsheet range also carries a picture
/// of itself, but the text is what was meant), then a bitmap.
pub fn read(dir: &std::path::Path) -> Pasted {
    let Ok(mut cb) = arboard::Clipboard::new() else { return Pasted::Text };
    if let Ok(files) = cb.get().file_list() {
        let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            return Pasted::Files(files);
        }
    }
    if cb.get_text().is_ok_and(|t| !t.trim().is_empty()) {
        return Pasted::Text;
    }
    let Ok(img) = cb.get_image() else { return Pasted::Text };
    let _ = std::fs::create_dir_all(dir);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = dir.join(format!("anh-dan-{stamp}.png"));
    match image::save_buffer(&path, &img.bytes, img.width as u32, img.height as u32, image::ExtendedColorType::Rgba8) {
        Ok(()) => Pasted::Image(path),
        Err(_) => Pasted::Text,
    }
}

/// Put an RGBA bitmap on the clipboard (screenshots; Windows only for now).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn put_image(width: usize, height: usize, rgba: Vec<u8>) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_image(arboard::ImageData { width, height, bytes: rgba.into() }).map_err(|e| e.to_string())
}
