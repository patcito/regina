//! The window's size, kept in `window.json` (0.1.27's file, the same shape) so the
//! next start opens the window as it was left. Exact's hosts take only an initial
//! size and give an app no call to place or move its window: on Linux the
//! `regina` launcher reads this file and passes the size as `EXACT_SIZE`, which
//! is as far as the host goes (a Wayland client cannot place its own window, and
//! 0.1.27 centred it there too). macOS and Windows open at app.json's size.

use regina_app::settings_file::app_dir;
use serde_json::{json, Value};
use std::path::PathBuf;

fn path(dir: &std::path::Path) -> PathBuf {
    dir.join("window.json")
}

/// The size kept, in logical pixels.
#[allow(dead_code)]
pub fn size() -> Option<(f64, f64)> {
    size_in(&app_dir())
}

fn size_in(dir: &std::path::Path) -> Option<(f64, f64)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path(dir)).ok()?).ok()?;
    let b = v.get("bounds")?.as_array()?;
    let (w, h) = (b.get(2)?.as_f64()?, b.get(3)?.as_f64()?);
    (w >= 480.0 && h >= 320.0).then_some((w, h))
}

/// Keeps `w` x `h`; the rest of the file (the state, the place and display of an older app's) stays.
pub fn save(w: f64, h: f64) -> Result<(), String> {
    save_in(&app_dir(), w, h)
}

fn save_in(dir: &std::path::Path, w: f64, h: f64) -> Result<(), String> {
    if !(w.is_finite() && h.is_finite()) || w < 480.0 || h < 320.0 || w > 16000.0 || h > 16000.0 {
        return Ok(());
    }
    let p = path(dir);
    let mut v: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let (x, y) = v.get("bounds").and_then(Value::as_array).map(|b| (b.first().cloned().unwrap_or(json!(0.0)), b.get(1).cloned().unwrap_or(json!(0.0)))).unwrap_or((json!(0.0), json!(0.0)));
    let (w, h) = (w.round(), h.round());
    if size_in(dir) == Some((w, h)) {
        return Ok(());
    }
    v["bounds"] = json!([x, y, w, h]);
    if v.get("state").is_none() {
        v["state"] = json!("windowed");
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n").map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", p.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_is_kept_in_0_1_27s_shape_and_the_rest_of_the_file_stays() {
        let d = std::env::temp_dir().join(format!("regina-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(size_in(&d), None);
        save_in(&d, 1333.4, 777.0).unwrap();
        assert_eq!(size_in(&d), Some((1333.0, 777.0)));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path(&d)).unwrap()).unwrap();
        assert_eq!((v["state"].as_str(), v["bounds"].as_array().map(Vec::len)), (Some("windowed"), Some(4)));
        // An older app's file: its state, place and display stay, the size changes.
        std::fs::write(path(&d), r#"{"state":"maximized","bounds":[10.0,20.0,1280.0,820.0],"display":"abc"}"#).unwrap();
        save_in(&d, 1000.0, 700.0).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path(&d)).unwrap()).unwrap();
        assert_eq!((v["state"].as_str(), v["display"].as_str(), v["bounds"][0].as_f64(), v["bounds"][2].as_f64()), (Some("maximized"), Some("abc"), Some(10.0), Some(1000.0)));
        // A silly size (a window minimised to nothing, a NaN) is never kept.
        save_in(&d, 10.0, 10.0).unwrap();
        save_in(&d, f64::NAN, 700.0).unwrap();
        assert_eq!(size_in(&d), Some((1000.0, 700.0)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
