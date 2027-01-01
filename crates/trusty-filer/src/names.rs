//! Name rules: equal names, and entries Filer never touches.

use std::fs::Metadata;
use std::path::Path;

use unicode_normalization::UnicodeNormalization;

/// Folder extensions the Finder shows as one item. Not complete: an installed
/// application can claim more. The bundle bit and `Contents/Info.plist` catch
/// others (`Facts::is_package`).
const PACKAGE_EXTENSIONS: &[&str] = &[
    "abbu",
    "action",
    "aplibrary",
    "app",
    "appex",
    "band",
    "bundle",
    "component",
    "docarchive",
    "download",
    "dsym",
    "fcpbundle",
    "framework",
    "graffle",
    "imovielibrary",
    "kext",
    "key",
    "logicx",
    "mdimporter",
    "migratedphotolibrary",
    "mpkg",
    "musiclibrary",
    "numbers",
    "pages",
    "photolibrary",
    "photoslibrary",
    "pkg",
    "playground",
    "plugin",
    "prefpane",
    "pvm",
    "qlgenerator",
    "rtfd",
    "saver",
    "scptd",
    "sparsebundle",
    "textbundle",
    "theater",
    "tvlibrary",
    "utm",
    "vmwarevm",
    "vst",
    "vst3",
    "wdgt",
    "workflow",
    "xcarchive",
    "xcodeproj",
    "xcworkspace",
    "xpc",
];

/// The key under which two names are one name: case folding, then NFC.
///
/// Why: a case-insensitive volume treats `A.txt` and `a.txt` as one entry.
/// What: the same mapping as `trusty_okf::bundle::paths::fold_key`. It folds a
/// little more than APFS, which only refuses more.
/// Test: `fold_key_joins_case_and_normalization`.
pub(crate) fn fold_key(name: &str) -> String {
    let folded: String = name
        .nfd()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect();
    folded.nfc().collect()
}

/// Whether a folder name alone marks a macOS package.
pub(crate) fn is_package_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PACKAGE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

/// Whether a name is hidden by its leading dot.
pub(crate) fn is_dot_name(name: &str) -> bool {
    name.starts_with('.')
}

/// Whether the Finder's hidden flag is set. Always false off macOS.
pub(crate) fn has_hidden_flag(meta: &Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        /// `UF_HIDDEN` from `<sys/stat.h>`.
        const UF_HIDDEN: u32 = 0x8000;
        meta.st_flags() & UF_HIDDEN != 0
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = meta;
        false
    }
}

/// Whether a file is a README: `readme` in any case, then the end of the name
/// or a character that is no letter (`README.md`, `readme-dev.txt`).
pub(crate) fn is_readme(name: &str) -> bool {
    fold_key(name)
        .strip_prefix("readme")
        .is_some_and(|rest| !rest.starts_with(char::is_alphabetic))
}

/// Whether a file marks its folder as a skill.
pub(crate) fn is_skill_file(name: &str) -> bool {
    fold_key(name) == "skill.md"
}
