//! A font family the person picked (settings.json `font_family`, 0.1.27's key): the
//! files of the installed font that carries that name, found with fontconfig
//! (`fc-match`, Linux and any system that has it) or, without it, by looking for
//! the family's name in the font folders of the system. Nothing is installed or
//! bundled: a family that is not there is not an error here, the caller keeps the
//! bundled JetBrains Mono.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The files of one family: its upright face, its italic when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    /// The upright face.
    pub regular: PathBuf,
    /// The italic face, when the family has a file for it.
    pub italic: Option<PathBuf>,
}

/// The folders fonts are installed in.
fn folders() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    let mut dirs = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
        home.join(".local/share/fonts"),
        home.join(".fonts"),
        PathBuf::from("/System/Library/Fonts"),
        PathBuf::from("/Library/Fonts"),
        home.join("Library/Fonts"),
    ];
    if let Some(root) = std::env::var_os("SystemRoot") {
        dirs.push(PathBuf::from(root).join("Fonts"));
    }
    dirs
}

fn fc(args: &[&str]) -> Option<String> {
    let out = Command::new(args[0]).args(&args[1..]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A family name as a comparison key: letters and digits, lower case ("Fira Code" = "firacode").
fn key(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// `fc-match`'s answer for `family` in a style, when the face it chose is the family asked for (fontconfig
/// always answers: the nearest font, which is not the font asked for).
fn matched(family: &str, style: &str) -> Option<PathBuf> {
    let out = fc(&["fc-match", "-f", "%{family}\t%{file}\t%{style}\n", &format!("{family}:style={style}")])?;
    let mut parts = out.trim_end().splitn(3, '\t');
    let (names, file) = (parts.next()?, parts.next()?);
    let wanted = key(family);
    names.split(',').any(|n| key(n) == wanted).then(|| PathBuf::from(file))
}

/// Picks a family's upright and italic file out of a list of font files by their names.
pub fn pick(files: &[PathBuf], family: &str) -> Option<Family> {
    let wanted = key(family);
    if wanted.is_empty() {
        return None;
    }
    let stem = |p: &Path| key(p.file_stem().and_then(|s| s.to_str()).unwrap_or_default());
    let mut ours: Vec<&PathBuf> = files
        .iter()
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("ttf" | "otf" | "ttc")))
        .filter(|p| stem(p).starts_with(&wanted))
        .collect();
    // The shortest names are the family's own plain files (FiraCode-Regular before FiraCodeRetina).
    ours.sort_by_key(|p| (stem(p).len(), p.to_path_buf()));
    let plain = |p: &&&PathBuf| {
        let s = stem(p);
        !["bold", "italic", "oblique", "light", "thin", "medium", "semibold", "extrabold", "black", "retina"].iter().any(|w| s.contains(w))
    };
    let regular = ours.iter().find(plain).or_else(|| ours.first())?;
    let italic = ours.iter().find(|p| {
        let s = stem(p);
        (s.contains("italic") || s.contains("oblique")) && !s.contains("bold")
    });
    Some(Family { regular: (**regular).clone(), italic: italic.map(|p| (**p).clone()) })
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 {
                walk(&p, depth - 1, out);
            }
        } else {
            out.push(p);
        }
    }
}

/// The installed font named `family`, or `None` (the bundled one stays).
pub fn find(family: &str) -> Option<Family> {
    let family = family.trim();
    if family.is_empty() || family == "System Mono" || family == "JetBrains Mono" {
        return None;
    }
    if let Some(regular) = matched(family, "Regular").or_else(|| matched(family, "Book")) {
        let italic = matched(family, "Italic").filter(|p| *p != regular);
        return Some(Family { regular, italic });
    }
    let mut files = Vec::new();
    for d in folders() {
        walk(&d, 3, &mut files);
    }
    pick(&files, family)
}

/// The monospace families installed (fontconfig's list), for the Settings picker; empty without fontconfig.
pub fn monospace_families() -> Vec<String> {
    let Some(out) = fc(&["fc-list", ":spacing=mono", "family"]) else { return Vec::new() };
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty() && !n.contains("Emoji") && !n.contains("SignWriting"))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|n| PathBuf::from(format!("/fonts/{n}"))).collect()
    }

    #[test]
    fn a_family_is_its_plain_file_and_its_italic() {
        let all = files(&["FiraCode-Bold.ttf", "FiraCode-Regular.ttf", "FiraCode-Retina.ttf", "FiraCode-Italic.ttf", "FiraMono-Regular.ttf", "Other.ttf"]);
        let f = pick(&all, "Fira Code").unwrap();
        assert_eq!(f.regular, PathBuf::from("/fonts/FiraCode-Regular.ttf"));
        assert_eq!(f.italic, Some(PathBuf::from("/fonts/FiraCode-Italic.ttf")));
        assert!(pick(&all, "Nothing Like It").is_none());
        assert!(pick(&all, "").is_none());
        // A variable font is one file.
        let v = pick(&files(&["Iosevka[wght].ttf"]), "Iosevka").unwrap();
        assert_eq!((v.regular, v.italic), (PathBuf::from("/fonts/Iosevka[wght].ttf"), None));
        // Not a font file.
        assert!(pick(&files(&["FiraCode.txt"]), "Fira Code").is_none());
    }

    #[test]
    fn what_fontconfig_does_not_have_is_not_a_match() {
        assert!(find("A Family That Is Surely Not Installed 12345").is_none());
        assert!(find("System Mono").is_none());
        assert!(find("").is_none());
    }
}
