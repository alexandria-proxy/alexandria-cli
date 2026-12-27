use std::path::Path;

pub(super) const label: &str = "org.alexandria.daemon";
#[cfg(target_os = "macos")]
use super::bsd::uid_key;
#[cfg(all(test, not(target_os = "macos")))]
const uid_key: &str = "ALEXANDRIA_CTL_UID";

pub(super) fn make(exe: &Path, uid: u32) -> Result<String, String> {
    let exe = exe
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or("invalid executable path for launchd")?;
    let exe = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>-daemon</string>
        <string>-service</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>ALEXANDRIA_DIR</key>
        <string></string>
        <key>{uid_key}</key>
        <string>{uid}</string>
    </dict>
    <key>Umask</key>
    <integer>63</integer>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
</dict>
</plist>
"#
    ))
}

pub(super) fn ours(txt: &str) -> bool {
    let key = format!("<key>{uid_key}</key>");
    let job = format!("<string>{label}</string>");
    let mut uid = txt.lines().map(str::trim).skip_while(|ln| *ln != key);
    uid.next();
    uid.next()
        .and_then(|ln| ln.strip_prefix("<string>")?.strip_suffix("</string>"))
        .is_some_and(|id| id.parse::<u32>().is_ok_and(|id| id != u32::MAX))
        && txt.lines().any(|ln| ln.trim() == job)
        && txt
            .lines()
            .any(|ln| ln.trim() == "<string>-daemon</string>")
        && txt
            .lines()
            .any(|ln| ln.trim() == "<string>-service</string>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job() {
        let txt = make(Path::new("/usr/local/bin/A & B <test>"), 501).unwrap();
        assert!(txt.contains("<string>/usr/local/bin/A &amp; B &lt;test&gt;</string>"));
        assert!(txt.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(ours(&txt));
        assert!(!ours(&txt.replace("-service", "--service")));
        assert!(!ours(
            &txt.replace("<string>501</string>", "<string>4294967295</string>")
        ));
    }
}
