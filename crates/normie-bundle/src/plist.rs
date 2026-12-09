//! `Info.plist`, `PkgInfo`, and entitlements generation and validation.

/// Empty Hardened Runtime entitlements plist (`<dict/>`) for Normie.
pub const EMPTY_ENTITLEMENTS_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict/>
</plist>
"#;

/// Standard `PkgInfo` content for a macOS application bundle.
pub const PKG_INFO_BYTES: &[u8; 8] = b"APPL????";

/// Metadata written into `Normie.app/Contents/Info.plist`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleMetadata {
    pub bundle_identifier: String,
    pub executable: String,
    pub name: String,
    pub display_name: String,
    pub short_version: String,
    pub bundle_version: String,
    pub icon_file: String,
    pub category: String,
    pub minimum_system_version: String,
    pub copyright: String,
}

impl BundleMetadata {
    /// Default Normie macOS bundle metadata for a release or development version.
    pub fn normie(version: impl Into<String>) -> Self {
        let version = version.into();
        Self {
            bundle_identifier: "dev.normie.app".to_string(),
            executable: "Normie".to_string(),
            name: "Normie".to_string(),
            display_name: "Normie".to_string(),
            short_version: version.clone(),
            bundle_version: version,
            icon_file: "AppIcon.icns".to_string(),
            category: "public.app-category.productivity".to_string(),
            minimum_system_version: "13.0".to_string(),
            copyright: "Copyright © 2026 Chris Bailey".to_string(),
        }
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders an XML `Info.plist` for `Normie.app`.
pub fn render_info_plist(meta: &BundleMetadata) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>{display_name}</string>
  <key>CFBundleExecutable</key>
  <string>{executable}</string>
  <key>CFBundleIconFile</key>
  <string>{icon_file}</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_identifier}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{name}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{short_version}</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleVersion</key>
  <string>{bundle_version}</string>
  <key>LSApplicationCategoryType</key>
  <string>{category}</string>
  <key>LSMinimumSystemVersion</key>
  <string>{minimum_system_version}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSHumanReadableCopyright</key>
  <string>{copyright}</string>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
"#,
        display_name = escape_xml(&meta.display_name),
        executable = escape_xml(&meta.executable),
        icon_file = escape_xml(&meta.icon_file),
        bundle_identifier = escape_xml(&meta.bundle_identifier),
        name = escape_xml(&meta.name),
        short_version = escape_xml(&meta.short_version),
        bundle_version = escape_xml(&meta.bundle_version),
        category = escape_xml(&meta.category),
        minimum_system_version = escape_xml(&meta.minimum_system_version),
        copyright = escape_xml(&meta.copyright),
    )
}

/// Renders an XML `Info.plist` for the `v0.2.0` `Squirrel.framework` transition stub.
pub fn render_squirrel_framework_info_plist(minimum_system_version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>Squirrel</string>
  <key>CFBundleIdentifier</key>
  <string>dev.normie.app.ShipItBridge</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Squirrel</string>
  <key>CFBundlePackageType</key>
  <string>FMWK</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>{minimum_system_version}</string>
</dict>
</plist>
"#,
        minimum_system_version = escape_xml(minimum_system_version),
    )
}

/// Returns `true` when `entitlements_xml` represents an empty `<dict/>` (no entitlements).
pub fn is_empty_entitlements(entitlements_xml: &str) -> bool {
    let stripped = strip_xml_comments(entitlements_xml);
    let compact: String = stripped.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("<dict/>") || compact.contains("<dict></dict>")
}

fn strip_xml_comments(mut input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while let Some(start) = input.find("<!--") {
        out.push_str(&input[..start]);
        let rest = &input[start + 4..];
        if let Some(end) = rest.find("-->") {
            input = &rest[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(input);
    out
}
