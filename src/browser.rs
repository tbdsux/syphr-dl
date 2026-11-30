//! The browser extension's way in. Browsers start this binary as a native messaging host, which passes the
//! extension's links to the running Syphr (or starts it). At each launch the app registers itself as that host with
//! the browsers it finds, so installing the extension is all a user has to do.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Deserialize;
use serde_json::json;

use crate::instance::{self, AddRequest};

const HOST: &str = "dev.tbdsux.syphr";
/// The Chromium extension's ID, fixed by the `key` in its manifest.
const CHROME_ORIGINS: &[&str] = &["chrome-extension://iednphmemehlafppolfkgmfjejchcmoj/"];
const FIREFOX_ID: &str = "syphr@tbdsux.dev";
/// Bigger messages are refused rather than read; the extension sends a few links at most.
const MAX_MESSAGE: u32 = 4 << 20;

/// Whether a browser started this process as its native messaging host: Chromium passes the caller's origin, Firefox
/// the manifest path and the extension's ID.
pub fn is_host_launch(args: &[String]) -> bool {
    args.first().is_some_and(|a| a.starts_with("chrome-extension://")) || args.get(1).is_some_and(|a| a == FIREFOX_ID)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Message {
    /// Whether Syphr answers, for the extension's status.
    Ping,
    Add {
        urls: Vec<String>,
        #[serde(default)]
        silent: bool,
    },
}

/// Answers the extension's messages until the browser closes the pipe.
pub fn run_host() {
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    while let Some(message) = read_message(&mut input) {
        let reply = match serde_json::from_slice::<Message>(&message) {
            Ok(message) => handle(message),
            Err(e) => json!({ "ok": false, "error": format!("Unknown message: {e}") }),
        };
        if write_message(&mut output, &reply).is_err() {
            break;
        }
    }
}

fn handle(message: Message) -> serde_json::Value {
    let version = env!("CARGO_PKG_VERSION");
    match message {
        // An empty silent request changes nothing in the app.
        Message::Ping => {
            let running = instance::forward(&AddRequest { silent: true, ..Default::default() });
            json!({ "ok": true, "version": version, "running": running })
        }
        Message::Add { urls, silent } => {
            // Only web links, and never a folder or name: the links come from whatever page the user is on.
            let urls: Vec<String> = urls.into_iter().filter(|u| crate::links::is_web_link(u)).collect();
            if urls.is_empty() {
                return json!({ "ok": false, "error": "No links to download." });
            }
            let request = AddRequest { urls, silent, ..Default::default() };
            if instance::forward(&request) {
                return json!({ "ok": true, "version": version });
            }
            match launch(&request) {
                Ok(()) => json!({ "ok": true, "version": version, "launched": true }),
                Err(e) => json!({ "ok": false, "error": format!("Couldn't start Syphr: {e}") }),
            }
        }
    }
}

/// Starts Syphr with the request on its command line, detached so it outlives this host.
fn launch(request: &AddRequest) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(&request.urls).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if request.silent {
        command.arg("--silent");
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // Chrome runs hosts in a job that is closed with them; leave it when allowed.
        if command.creation_flags(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB).spawn().is_ok() {
            return Ok(());
        }
        command.creation_flags(DETACHED_PROCESS);
    }
    command.spawn().map(drop)
}

/// One message: a native-endian length, then that many bytes of JSON. None at the end of input.
fn read_message(input: &mut impl Read) -> Option<Vec<u8>> {
    let mut len = [0; 4];
    input.read_exact(&mut len).ok()?;
    let len = u32::from_ne_bytes(len);
    if len > MAX_MESSAGE {
        return None;
    }
    let mut message = vec![0; len as usize];
    input.read_exact(&mut message).ok()?;
    Some(message)
}

fn write_message(output: &mut impl Write, value: &serde_json::Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    output.write_all(&(bytes.len() as u32).to_ne_bytes())?;
    output.write_all(&bytes)?;
    output.flush()
}

/// Registers this binary as the extension's host with every browser that has a profile here. Runs on each launch, so
/// the path stays right after the app moves or updates.
pub fn register() {
    let Ok(exe) = std::env::current_exe() else { return };
    let manifest = |key: &str, allowed: serde_json::Value| {
        let value = json!({
            "name": HOST,
            "description": "Syphr download manager",
            "path": exe,
            "type": "stdio",
            key: allowed,
        });
        serde_json::to_string_pretty(&value).expect("manifest serializes")
    };
    let chrome = manifest("allowed_origins", json!(CHROME_ORIGINS));
    let firefox = manifest("allowed_extensions", json!([FIREFOX_ID]));
    std::thread::spawn(move || {
        if let Err(e) = register_all(&chrome, &firefox) {
            eprintln!("Couldn't register the browser extension's host: {e}");
        }
    });
}

#[cfg(not(windows))]
fn register_all(chrome: &str, firefox: &str) -> io::Result<()> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // (browser's own folder, its hosts folder, whether it's Firefox)
    let browsers: Vec<(PathBuf, PathBuf, bool)> = if cfg!(target_os = "macos") {
        let support = home.join("Library/Application Support");
        let mut list: Vec<_> = [
            "Google/Chrome",
            "Google/Chrome Beta",
            "Google/Chrome Canary",
            "Chromium",
            "Microsoft Edge",
            "BraveSoftware/Brave-Browser",
            "Vivaldi",
            "Arc/User Data",
        ]
        .iter()
        .map(|dir| (support.join(dir), support.join(dir).join("NativeMessagingHosts"), false))
        .collect();
        list.push((support.join("Firefox"), support.join("Mozilla/NativeMessagingHosts"), true));
        list
    } else {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let mut list: Vec<_> = [
            "google-chrome",
            "google-chrome-beta",
            "chromium",
            "microsoft-edge",
            "BraveSoftware/Brave-Browser",
            "vivaldi",
        ]
        .iter()
        .map(|dir| (config.join(dir), config.join(dir).join("NativeMessagingHosts"), false))
        .collect();
        list.push((home.join(".mozilla"), home.join(".mozilla/native-messaging-hosts"), true));
        list
    };
    for (browser, hosts, is_firefox) in browsers {
        if browser.is_dir() {
            write_if_changed(&hosts.join(format!("{HOST}.json")), if is_firefox { firefox } else { chrome })?;
        }
    }
    Ok(())
}

/// Windows finds hosts through the registry, which points at manifests kept in Syphr's folder.
#[cfg(windows)]
fn register_all(chrome: &str, firefox: &str) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = crate::ui::settings::data_dir().join("browser");
    let (chrome_path, firefox_path) = (dir.join("chrome.json"), dir.join("firefox.json"));
    write_if_changed(&chrome_path, chrome)?;
    write_if_changed(&firefox_path, firefox)?;
    let keys = [
        ("Google\\Chrome", &chrome_path),
        ("Chromium", &chrome_path),
        ("Microsoft\\Edge", &chrome_path),
        ("BraveSoftware\\Brave-Browser", &chrome_path),
        ("Vivaldi", &chrome_path),
        ("Mozilla", &firefox_path),
    ];
    for (browser, path) in keys {
        let key = format!("HKCU\\Software\\{browser}\\NativeMessagingHosts\\{HOST}");
        Command::new("reg")
            .args(["add", &key, "/ve", "/t", "REG_SZ", "/f", "/d"])
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
    }
    Ok(())
}

fn write_if_changed(path: &Path, text: &str) -> io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().expect("manifest has a parent"))?;
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn spots_browser_launches() {
        assert!(is_host_launch(&args(&["chrome-extension://abc/", "--parent-window=0"])));
        assert!(is_host_launch(&args(&["/path/dev.tbdsux.syphr.json", FIREFOX_ID])));
        assert!(!is_host_launch(&args(&["https://a.com/x.zip"])));
        assert!(!is_host_launch(&args(&[])));
    }

    #[test]
    fn frames_messages() {
        let mut buffer = Vec::new();
        write_message(&mut buffer, &json!({ "action": "ping" })).unwrap();
        let mut input = buffer.as_slice();
        let message = read_message(&mut input).unwrap();
        assert!(matches!(serde_json::from_slice(&message).unwrap(), Message::Ping));
        assert_eq!(read_message(&mut input), None);
        let add: Message = serde_json::from_str(r#"{"action":"add","urls":["https://a.com/x"]}"#).unwrap();
        assert!(matches!(add, Message::Add { silent: false, .. }));
        let huge = (MAX_MESSAGE + 1).to_ne_bytes();
        assert_eq!(read_message(&mut huge.as_slice()), None);
        // Links that aren't web links are dropped before anything is sent.
        let reply = handle(Message::Add { urls: vec!["file:///etc/passwd".into()], silent: true });
        assert_eq!(reply["ok"], false);
    }
}
