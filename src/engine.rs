//! Starting, finding and stopping linux-wallpaperengine processes.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::settings::{Settings, state_dir};

pub const ENGINE: &str = "linux-wallpaperengine";
const SYSTEM_DIR: &str = "/opt/linux-wallpaperengine";

/// An engine installed for this user is preferred over the system one; removing the folder goes back to it.
fn local_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join(".local/opt/linux-wallpaperengine");
    dir.join("bin").join(ENGINE).is_file().then_some(dir)
}

/// Whether the engine in use knows --zoom, which not every build does.
pub fn can_resize() -> bool {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    *KNOWN.get_or_init(|| {
        let out = Command::new(engine_command()).arg("--help").stdin(Stdio::null()).output();
        out.is_ok_and(|o| [o.stdout, o.stderr].iter().any(|text| String::from_utf8_lossy(text).contains("--zoom")))
    })
}

/// The engine command; WPE_GUI_ENGINE overrides it (used by the tests to drive a fake engine).
fn engine_command() -> String {
    if let Ok(name) = std::env::var("WPE_GUI_ENGINE") {
        return name;
    }
    match local_dir() {
        Some(dir) => dir.join("bin").join(ENGINE).to_string_lossy().into_owned(),
        None => ENGINE.to_string(),
    }
}

/// Upstream issue #628: without this preload, CEF aborts at startup with "close symbol missing".
fn libcef() -> PathBuf {
    local_dir().unwrap_or_else(|| PathBuf::from(SYSTEM_DIR)).join("libcef.so")
}

pub fn log_path() -> PathBuf {
    state_dir().join("linux-wallpaperengine.log")
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn engine_tmp() -> PathBuf {
    std::env::temp_dir().join(format!("wpe-gui-engine-{}", uid()))
}

pub fn connected_screens() -> Vec<String> {
    let out = Command::new("xrandr").arg("--query").stdin(Stdio::null()).stderr(Stdio::null()).output();
    let Ok(out) = out else { return Vec::new() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(" connected"))
        .filter_map(|l| l.split_whitespace().next().map(String::from))
        .collect()
}

fn own_pids() -> Vec<u32> {
    use std::os::unix::fs::MetadataExt;
    let me = uid();
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            (e.metadata().ok()?.uid() == me).then_some(pid)
        })
        .collect()
}

fn argv(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let mut args: Vec<String> = raw.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    if args.last().is_some_and(String::is_empty) {
        args.pop();
    }
    Some(args)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// All engine processes as (pid, argv), including CEF helpers, which run the same binary.
fn processes() -> Vec<(u32, Vec<String>)> {
    // The wrapper scripts exec ./linux-wallpaperengine, so argv[0] or argv[1] carries the name.
    let command = engine_command();
    let name = basename(&command);
    own_pids()
        .into_iter()
        .filter_map(|pid| {
            let a = argv(pid)?;
            a.iter().take(2).any(|x| basename(x) == name).then_some((pid, a))
        })
        .collect()
}

fn is_cef_helper(argv: &[String]) -> bool {
    argv.iter().any(|a| a.starts_with("--type="))
}

pub fn running_background_id() -> Option<String> {
    processes().into_iter().find_map(|(_, a)| {
        let i = a.iter().position(|x| x == "--bg")?;
        a.get(i + 1).cloned()
    })
}

fn kill(pids: &[u32], sig: i32) {
    for &pid in pids {
        unsafe {
            libc::kill(pid as libc::pid_t, sig);
        }
    }
}

/// Stop every engine process; true if any was running.
pub fn stop() -> bool {
    let procs = processes();
    let pids: Vec<u32> = procs.iter().map(|(p, _)| *p).collect();
    if procs.iter().any(|(_, a)| is_cef_helper(a)) {
        // Web wallpaper: a graceful stop crashes in CEF's shutdown (upstream #680), and if the helpers
        // die first the browser process crashes on its dead zygote. Kill the whole tree at once.
        kill(&pids, libc::SIGKILL);
    } else {
        kill(&pids, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && pids.iter().any(|p| Path::new(&format!("/proc/{p}")).exists()) {
        std::thread::sleep(Duration::from_millis(100));
    }
    kill(&pids, libc::SIGKILL);
    let _ = std::fs::remove_dir_all(engine_tmp());
    !pids.is_empty()
}

/// The --zoom value for the wallpaper being started, or None for its normal size.
fn zoom(s: &Settings) -> Option<String> {
    let size = s.sizes.get(&s.last_wallpaper).copied().unwrap_or(100).clamp(20, 200);
    (size != 100).then(|| format!("{:.2}", size as f64 / 100.0))
}

pub fn build_command(background_id: &str, properties: &[String], s: &Settings) -> Vec<String> {
    // --layer background keeps it below Conky; the default 'bottom' layer draws over it.
    let engine = engine_command();
    let mut cmd: Vec<String> = [
        engine.as_str(), "--screen-root", &s.screen, "--bg", background_id, "--scaling", &s.scaling, "--clamp", &s.clamp,
        "--layer", "background", "--fps",
    ]
    .iter()
    .map(|x| x.to_string())
    .collect();
    cmd.push(s.fps.to_string());
    if s.mute {
        cmd.push("--silent".into());
    } else {
        cmd.push("--volume".into());
        cmd.push(s.volume.to_string());
    }
    if !s.audio_processing {
        cmd.push("--no-audio-processing".into());
    }
    if s.disable_particles {
        cmd.push("--disable-particles".into());
    }
    if s.disable_mouse {
        cmd.push("--disable-mouse".into());
    }
    if s.disable_parallax {
        cmd.push("--disable-parallax".into());
    }
    // An engine that doesn't know the option would refuse to start.
    if let Some(zoom) = zoom(s).filter(|_| can_resize()) {
        cmd.push("--zoom".into());
        cmd.push(zoom);
    }
    for p in properties {
        cmd.push("--set-property".into());
        cmd.push(p.clone());
    }
    cmd
}

pub fn start(background_id: &str, properties: &[String], s: &Settings, uses_cef: bool) -> std::io::Result<()> {
    stop();
    std::fs::create_dir_all(state_dir())?;
    // CEF creates a new cache dir under $TMPDIR on every run and never removes it; stop() wipes this one.
    let tmp = engine_tmp();
    std::fs::create_dir_all(&tmp)?;
    let cmd = build_command(background_id, properties, s);
    let log = log_path();
    if log.exists() {
        // keep the previous run's log, e.g. the one started at login
        let _ = std::fs::rename(&log, log.with_file_name("linux-wallpaperengine.log.prev"));
    }
    let out = std::fs::File::create(&log)?;
    let err = out.try_clone()?;
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]).env("TMPDIR", &tmp).stdin(Stdio::null()).stdout(out).stderr(err);
    let libcef = libcef();
    if uses_cef && libcef.is_file() {
        let preload = match std::env::var("LD_PRELOAD") {
            Ok(old) if !old.is_empty() => format!("{}:{old}", libcef.display()),
            _ => libcef.display().to_string(),
        };
        c.env("LD_PRELOAD", preload);
    }
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = c.spawn()?;
    // Reap it in the background so it never lingers as a zombie while we keep running.
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..50 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Drives a fake engine (a shell script) through start, restart and stop. HOME, TMPDIR and the
    /// engine name point into a scratch directory, so the real wallpaper and its log are untouched.
    #[test]
    fn start_restart_stop_with_fake_engine() {
        let root = std::env::temp_dir().join(format!("wpe-gui-test-{}", std::process::id()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("fake-wpe-engine");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"args: $*\"\necho \"tmpdir: $TMPDIR\"\necho \"sid: $(ps -o sid= -p $$)\"\ntrap 'exit 0' TERM\nsleep 30 & wait\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("TMPDIR", root.join("tmp"));
            std::env::set_var("WPE_GUI_ENGINE", "fake-wpe-engine");
            std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()));
        }
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        assert_eq!(running_background_id(), None);
        assert!(!stop());

        let s = Settings { screen: "DP-1".into(), ..Default::default() };
        start("111", &["x=1".into()], &s, false).unwrap();
        assert!(wait_until(|| running_background_id().as_deref() == Some("111")));
        let first: Vec<u32> = processes().iter().map(|(p, _)| *p).collect();
        assert!(wait_until(|| std::fs::read_to_string(log_path()).unwrap_or_default().contains("sid:")));
        let log = std::fs::read_to_string(log_path()).unwrap();
        assert!(log.contains("args: --screen-root DP-1 --bg 111"), "{log}");
        assert!(log.contains("--set-property x=1"), "{log}");
        assert!(log.contains(&format!("tmpdir: {}", engine_tmp().display())), "{log}");
        let sid: u32 = log.lines().find_map(|l| l.strip_prefix("sid: ")).unwrap().trim().parse().unwrap();
        assert!(first.contains(&sid), "engine must lead its own session: sid {sid}, pids {first:?}");

        start("222", &[], &s, false).unwrap();
        assert!(wait_until(|| running_background_id().as_deref() == Some("222")));
        assert!(first.iter().all(|p| !Path::new(&format!("/proc/{p}")).exists()), "old engine still running");
        let prev = std::fs::read_to_string(log_path().with_file_name("linux-wallpaperengine.log.prev")).unwrap();
        assert!(prev.contains("--bg 111"), "previous log not kept: {prev}");

        assert!(stop());
        assert_eq!(running_background_id(), None);
        assert!(!engine_tmp().exists());
        assert!(!stop());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sizes() {
        let mut s = Settings { last_wallpaper: "1".into(), ..Default::default() };
        assert_eq!(zoom(&s), None);
        s.sizes = [("1".to_string(), 75), ("2".to_string(), 5), ("3".to_string(), 100)].into();
        assert_eq!(zoom(&s).as_deref(), Some("0.75"));
        s.last_wallpaper = "2".into(); // a hand-edited config must not stop the engine from starting
        assert_eq!(zoom(&s).as_deref(), Some("0.20"));
        s.last_wallpaper = "3".into();
        assert_eq!(zoom(&s), None);
    }

    #[test]
    fn command_line() {
        let s = Settings { screen: "DP-1".into(), mute: false, volume: 40, disable_mouse: true, ..Default::default() };
        let cmd = build_command("123", &["a=1".into()], &s);
        // cmd[0] may be the fake engine of the other test, which runs in parallel
        assert_eq!(
            "linux-wallpaperengine ".to_string() + &cmd[1..].join(" "),
            "linux-wallpaperengine --screen-root DP-1 --bg 123 --scaling default --clamp clamp --layer background \
             --fps 30 --volume 40 --disable-mouse --set-property a=1"
        );
    }
}
