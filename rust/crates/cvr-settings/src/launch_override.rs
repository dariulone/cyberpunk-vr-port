//! CLI flag and environment variable launch mode override detection.

use std::ffi::OsStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOverride {
    ForceVr,
    ForceDesktop,
}

fn parse_flag(arg: &str) -> Option<LaunchOverride> {
    match arg.to_ascii_lowercase().as_str() {
        "--flat" | "--novr" | "--no-vr" | "--desktop" | "-flat" | "-novr" | "-no-vr" => Some(LaunchOverride::ForceDesktop),
        "--vr" | "-vr" => Some(LaunchOverride::ForceVr),
        _ => None,
    }
}

pub fn from_args_and_env<I, S, F>(args: I, mut env_var: F) -> Option<(LaunchOverride, String)>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    let mut cli = None;
    for raw in args {
        if let Some(arg) = raw.as_ref().to_str() {
            if let Some(mode) = parse_flag(arg) {
                cli = Some((mode, format!("CLI flag {arg}")));
            }
        }
    }
    if cli.is_some() {
        return cli;
    }
    if let Some(s) = env_var("CVR_FLAT").and_then(|v| v.into_string().ok()) {
        match s.trim_ascii().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return Some((LaunchOverride::ForceDesktop, "env CVR_FLAT".into())),
            "0" | "false" | "no" | "off" => return Some((LaunchOverride::ForceVr, "env CVR_FLAT".into())),
            _ => {}
        }
    }
    if let Some(s) = env_var("CVR_NO_VR").and_then(|v| v.into_string().ok()) {
        if matches!(s.trim_ascii().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on") {
            return Some((LaunchOverride::ForceDesktop, "env CVR_NO_VR".into()));
        }
    }
    None
}

pub fn detect() -> Option<(LaunchOverride, String)> {
    from_args_and_env(std::env::args_os().skip(1), |k| std::env::var_os(k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn flags_env_precedence_and_non_utf16() {
        let none = |_: &str| None;
        for f in ["--flat", "--novr", "--no-vr", "--desktop", "-flat", "-novr", "-no-vr", "--NoVR"] {
            assert_eq!(from_args_and_env([f], none), Some((LaunchOverride::ForceDesktop, format!("CLI flag {f}"))));
        }
        assert_eq!(from_args_and_env(["--VR"], none), Some((LaunchOverride::ForceVr, "CLI flag --VR".into())));
        assert_eq!(from_args_and_env(["--flat", "--vr"], none), Some((LaunchOverride::ForceVr, "CLI flag --vr".into())));
        assert_eq!(from_args_and_env([r"C:\--flat\Cyberpunk2077.exe", "-launcher-skip", "--flat=1"].into_iter().skip(1), none), None);
        assert_eq!(from_args_and_env(["--vr"], |_| Some(OsString::from("1"))), Some((LaunchOverride::ForceVr, "CLI flag --vr".into())));
        assert_eq!(from_args_and_env::<[&str; 0], _, _>([], |k| (k == "CVR_FLAT").then(|| OsString::from(" true "))), Some((LaunchOverride::ForceDesktop, "env CVR_FLAT".into())));
        assert_eq!(from_args_and_env::<[&str; 0], _, _>([], |k| (k == "CVR_FLAT").then(|| OsString::from("off"))), Some((LaunchOverride::ForceVr, "env CVR_FLAT".into())));
        assert_eq!(from_args_and_env::<[&str; 0], _, _>([], |k| Some(OsString::from(if k == "CVR_FLAT" { "maybe" } else { "yes" }))), Some((LaunchOverride::ForceDesktop, "env CVR_NO_VR".into())));
        assert_eq!(from_args_and_env::<[&str; 0], _, _>([], |k| (k == "CVR_NO_VR").then(|| OsString::from("0"))), None);
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let bad = OsString::from_wide(&[0xD800]);
            assert_eq!(from_args_and_env([bad.clone(), OsString::from("--flat")], none), Some((LaunchOverride::ForceDesktop, "CLI flag --flat".into())));
            assert_eq!(from_args_and_env([bad], |k| (k == "CVR_NO_VR").then(|| OsString::from("1"))), Some((LaunchOverride::ForceDesktop, "env CVR_NO_VR".into())));
        }
    }
}
