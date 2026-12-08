//! Application keys that ship inside Trill (such as Discogs' consumer key and
//! secret) come from a file outside the repository: `$TRILL_BUILD_KEYS`, else
//! `~/.config/trill/build-keys`, with one `NAME=value` per line. Without it
//! Trill still builds; plugins that need a key then ask for one.

fn main() {
    println!("cargo:rerun-if-env-changed=TRILL_BUILD_KEYS");
    let path = std::env::var_os("TRILL_BUILD_KEYS").map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config/trill/build-keys")));
    let mut keys = Vec::new();
    if let Some(path) = path {
        println!("cargo:rerun-if-changed={}", path.display());
        for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
            if let Some((name, value)) = line.trim().split_once('=')
                && !name.starts_with('#')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && value.chars().all(|c| c.is_ascii_graphic() && c != ';')
            {
                keys.push(format!("{}={}", name.trim(), value.trim()));
            }
        }
    }
    println!("cargo:rustc-env=TRILL_BUILT_IN_KEYS={}", keys.join(";"));
}
