//! Linux mute backend using WirePlumber's `wpctl` first, or PulseAudio's
//! `pactl` when `wpctl` is unavailable. The default output is resolved to a
//! concrete sink before muting and that pinned sink is the only one restored.
//! A sink that was already muted is left completely untouched.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Backend {
    commands: CommandPaths,
    command_timeout: Duration,
    restore_timeout: Duration,
    active: Option<ActiveMute>,
}

#[derive(Clone, Debug)]
struct CommandPaths {
    wpctl: PathBuf,
    pactl: PathBuf,
}

impl Default for Backend {
    fn default() -> Self {
        Self::with_timeouts(
            PathBuf::from("wpctl"),
            PathBuf::from("pactl"),
            COMMAND_TIMEOUT,
            RESTORE_TIMEOUT,
        )
    }
}

impl Backend {
    fn with_timeouts(
        wpctl: PathBuf,
        pactl: PathBuf,
        command_timeout: Duration,
        restore_timeout: Duration,
    ) -> Self {
        Self {
            commands: CommandPaths { wpctl, pactl },
            command_timeout,
            restore_timeout,
            active: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_commands(wpctl: PathBuf, pactl: PathBuf) -> Self {
        Self::with_timeouts(wpctl, pactl, COMMAND_TIMEOUT, RESTORE_TIMEOUT)
    }

    #[cfg(test)]
    fn with_timeouts_for_test(
        wpctl: PathBuf,
        pactl: PathBuf,
        command_timeout: Duration,
        restore_timeout: Duration,
    ) -> Self {
        Self::with_timeouts(wpctl, pactl, command_timeout, restore_timeout)
    }
}

#[derive(Debug)]
struct WpctlSink {
    id: String,
    name: Option<String>,
}

enum ActiveMute {
    Wpctl(WpctlSink),
    Pactl(String),
}

impl super::Backend for Backend {
    fn mute(&mut self) -> bool {
        if self.active.is_some() {
            return true;
        }

        if let Some((sink, muted)) = probe_wpctl(&self.commands.wpctl, self.command_timeout) {
            if muted {
                tracing::debug!(sink = %sink.id, "audio output is already muted; leaving it alone");
                return false;
            }
            if set_wpctl_mute(&self.commands.wpctl, &sink.id, true, self.command_timeout) {
                tracing::debug!(sink = %sink.id, backend = "wpctl", "muted audio output");
                self.active = Some(ActiveMute::Wpctl(sink));
                return true;
            }
            tracing::warn!(sink = %sink.id, "could not mute audio output with wpctl");
            return false;
        }

        if let Some((sink, muted)) = probe_pactl(&self.commands.pactl, self.command_timeout) {
            if muted {
                tracing::debug!(sink = %sink, "audio output is already muted; leaving it alone");
                return false;
            }
            if set_pactl_mute(&self.commands.pactl, &sink, true, self.command_timeout) {
                tracing::debug!(sink = %sink, backend = "pactl", "muted audio output");
                self.active = Some(ActiveMute::Pactl(sink));
                return true;
            }
            tracing::warn!(sink = %sink, "could not mute audio output with pactl");
            return false;
        }

        tracing::warn!(
            "cannot mute audio output: neither wpctl nor pactl has a usable default sink"
        );
        false
    }

    fn restore(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        match active {
            ActiveMute::Wpctl(sink) => restore_wpctl(
                &self.commands.wpctl,
                sink,
                self.command_timeout,
                self.restore_timeout,
            ),
            ActiveMute::Pactl(sink) => restore_pactl(
                &self.commands.pactl,
                sink,
                self.command_timeout,
                self.restore_timeout,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandError {
    Spawn,
    Failed,
    Timeout,
}

fn probe_wpctl(wpctl: &Path, timeout: Duration) -> Option<(WpctlSink, bool)> {
    let inspect = run_for(wpctl, &["inspect", "@DEFAULT_AUDIO_SINK@"], timeout).ok()?;
    let id = parse_wpctl_id(&inspect)?;
    let name = parse_wpctl_node_name(&inspect);
    let volume = run_for(wpctl, &["get-volume", &id], timeout).ok()?;
    let muted = parse_wpctl_muted(&volume)?;
    Some((WpctlSink { id, name }, muted))
}

fn parse_wpctl_id(output: &str) -> Option<String> {
    let first = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let rest = first.strip_prefix("id ")?;
    let id: String = rest
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    (!id.is_empty()).then_some(id)
}

fn parse_wpctl_node_name(output: &str) -> Option<String> {
    for line in output.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_start_matches('*').trim();
        if key != "node.name" {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

fn parse_wpctl_muted(output: &str) -> Option<bool> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Volume:"))?;
    Some(line.contains("[MUTED]"))
}

fn set_wpctl_mute(wpctl: &Path, id: &str, muted: bool, timeout: Duration) -> bool {
    run_for(
        wpctl,
        &["set-mute", id, if muted { "1" } else { "0" }],
        timeout,
    )
    .is_ok()
}

fn wpctl_sink_matches(
    wpctl: &Path,
    sink: &WpctlSink,
    deadline: Instant,
    per_command: Duration,
) -> Result<bool, CommandError> {
    let output = run_until(wpctl, &["inspect", &sink.id], deadline, per_command)?;
    if parse_wpctl_id(&output).as_deref() != Some(sink.id.as_str()) {
        return Ok(false);
    }
    match &sink.name {
        Some(expected) => Ok(parse_wpctl_node_name(&output).as_deref() == Some(expected.as_str())),
        None => Ok(true),
    }
}

fn restore_wpctl(
    wpctl: &Path,
    sink: WpctlSink,
    command_timeout: Duration,
    restore_timeout: Duration,
) {
    let deadline = Instant::now() + restore_timeout;
    match wpctl_sink_matches(wpctl, &sink, deadline, command_timeout) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                sink = %sink.id,
                "pinned audio output changed or disappeared; not restoring its mute"
            );
            return;
        }
        Err(CommandError::Timeout) => {
            tracing::warn!(
                sink = %sink.id,
                "timed out verifying pinned audio output; attempting bounded restore"
            );
        }
        Err(error) => {
            tracing::warn!(
                sink = %sink.id,
                ?error,
                "could not verify pinned audio output; attempting bounded restore"
            );
        }
    }
    if let Err(error) = restore_command(
        wpctl,
        &["set-mute", &sink.id, "0"],
        deadline,
        command_timeout,
    ) {
        tracing::warn!(
            sink = %sink.id,
            ?error,
            "could not restore muted audio output with wpctl"
        );
    }
}

fn default_pactl_sink(pactl: &Path, timeout: Duration) -> Option<String> {
    if let Ok(output) = run_for(pactl, &["get-default-sink"], timeout) {
        if let Some(name) = output.lines().map(str::trim).find(|line| !line.is_empty()) {
            return Some(name.to_owned());
        }
    }
    let info = run_for(pactl, &["info"], timeout).ok()?;
    parse_pactl_default_sink(&info)
}

fn parse_pactl_default_sink(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (key, value) = line.trim().split_once(':')?;
        (key.trim().eq_ignore_ascii_case("Default Sink"))
            .then(|| value.trim().to_owned())
            .filter(|name| !name.is_empty())
    })
}

fn parse_pactl_muted(output: &str) -> Option<bool> {
    let value = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("Mute:"))?
        .trim();
    if value.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if value.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

fn probe_pactl(pactl: &Path, timeout: Duration) -> Option<(String, bool)> {
    let sink = default_pactl_sink(pactl, timeout)?;
    let output = run_for(pactl, &["get-sink-mute", &sink], timeout).ok()?;
    let muted = parse_pactl_muted(&output)?;
    Some((sink, muted))
}

fn set_pactl_mute(pactl: &Path, sink: &str, muted: bool, timeout: Duration) -> bool {
    run_for(
        pactl,
        &["set-sink-mute", sink, if muted { "1" } else { "0" }],
        timeout,
    )
    .is_ok()
}

fn restore_pactl(pactl: &Path, sink: String, command_timeout: Duration, restore_timeout: Duration) {
    let deadline = Instant::now() + restore_timeout;
    if let Err(error) = restore_command(
        pactl,
        &["set-sink-mute", &sink, "0"],
        deadline,
        command_timeout,
    ) {
        tracing::warn!(
            sink = %sink,
            ?error,
            "could not restore muted audio output with pactl"
        );
    }
}

fn restore_command(
    program: &Path,
    args: &[&str],
    deadline: Instant,
    timeout: Duration,
) -> Result<String, CommandError> {
    run_until(program, args, deadline, timeout).or_else(|err| {
        if deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(60) {
            return Err(err);
        }
        std::thread::sleep(Duration::from_millis(40));
        run_until(program, args, deadline, timeout)
    })
}

fn run_for(program: &Path, args: &[&str], timeout: Duration) -> Result<String, CommandError> {
    run_with_deadline(program, args, Instant::now() + timeout)
}

/// Bounds a restore step by both the shared restore deadline and the
/// per-command timeout, so a hung command cannot extend restore without limit.
fn run_until(
    program: &Path,
    args: &[&str],
    deadline: Instant,
    per_command: Duration,
) -> Result<String, CommandError> {
    let deadline = deadline.min(Instant::now() + per_command);
    run_with_deadline(program, args, deadline)
}

// A child forked during fixture creation can inherit the writable script
// descriptor and make a parallel exec fail with ETXTBSY until the child execs.
#[cfg(test)]
static MOCK_SCRIPTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn run_with_deadline(
    program: &Path,
    args: &[&str],
    deadline: Instant,
) -> Result<String, CommandError> {
    if Instant::now() >= deadline {
        return Err(CommandError::Timeout);
    }
    #[cfg(test)]
    let guard = MOCK_SCRIPTS.read().unwrap();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| CommandError::Spawn)?;
    #[cfg(test)]
    drop(guard);
    let Some(mut stdout) = child.stdout.take() else {
        terminate(&mut child);
        return Err(CommandError::Spawn);
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    terminate(&mut child);
                    tracing::warn!(
                        program = %program.display(),
                        "audio control command timed out"
                    );
                    return Err(CommandError::Timeout);
                }
                thread::sleep(Duration::from_millis(10).min(remaining));
            }
            Err(error) => {
                terminate(&mut child);
                tracing::warn!(
                    %error,
                    program = %program.display(),
                    "audio control command failed"
                );
                return Err(CommandError::Failed);
            }
        }
    };
    if !status.success() {
        return Err(CommandError::Failed);
    }
    let mut output = String::new();
    stdout
        .read_to_string(&mut output)
        .map_err(|_| CommandError::Failed)?;
    Ok(output)
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_control::AudioControl;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "kova-audio-control-{}-{}-{}",
                std::process::id(),
                tag,
                id
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write_script(&self, name: &str, body: &str) {
            let path = self.0.join(name);
            let _guard = MOCK_SCRIPTS.write().unwrap();
            fs::write(&path, body).unwrap();
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn write_state(dir: &Path, name: &str, value: &str) {
        fs::write(dir.join(name), format!("{value}\n")).unwrap();
    }

    fn read_state(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn calls(dir: &Path) -> String {
        fs::read_to_string(dir.join("calls")).unwrap_or_default()
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for mock audio state"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wpctl_script(dir: &Path) -> String {
        format!(
            r#"#!/bin/sh
dir={dir}
printf '%s\n' "$*" >> "$dir/calls"
cmd="$1"
case "$cmd" in
  inspect)
    if [ -f "$dir/fail_inspect" ]; then exit 1; fi
    target="$2"
    if [ "$target" = "@DEFAULT_AUDIO_SINK@" ]; then
      IFS= read -r target < "$dir/default" || exit 1
    else
      if [ -f "$dir/hang_inspect_id" ]; then
        while :; do :; done
      fi
    fi
    if [ -f "$dir/gone_$target" ]; then exit 1; fi
    case "$target" in
      47) name="alsa_output.main" ;;
      99) name="alsa_output.other" ;;
      *) exit 1 ;;
    esac
    printf 'id %s, type PipeWire:Interface:Node\n    * node.name = "%s"\n' "$target" "$name"
    ;;
  get-volume)
    target="$2"
    if [ -f "$dir/gone_$target" ]; then exit 1; fi
    case "$target" in 47|99) ;; *) exit 1 ;; esac
    if [ -f "$dir/mute_$target" ]; then
      IFS= read -r muted < "$dir/mute_$target" || exit 1
    else
      muted=0
    fi
    if [ "$muted" = "1" ]; then
      printf 'Volume: 0.50 [MUTED]\n'
    else
      printf 'Volume: 0.50\n'
    fi
    ;;
  set-mute)
    if [ -f "$dir/fail_once" ]; then rm "$dir/fail_once"; exit 1; fi
    if [ -f "$dir/fail_set" ]; then exit 1; fi
    if [ -f "$dir/hang_set_mute" ]; then
      while :; do :; done
    fi
    target="$2"
    value="$3"
    if [ -f "$dir/gone_$target" ]; then exit 1; fi
    case "$target" in 47|99) ;; *) exit 1 ;; esac
    printf '%s\n' "$value" > "$dir/mute_$target"
    ;;
  *) exit 2 ;;
esac
"#,
            dir = shell_quote(dir)
        )
    }

    fn pactl_script(dir: &Path) -> String {
        format!(
            r#"#!/bin/sh
dir={dir}
printf '%s\n' "$*" >> "$dir/calls"
case "$1" in
  get-default-sink)
    if [ -f "$dir/info_only" ]; then exit 1; fi
    IFS= read -r sink < "$dir/default" || exit 1
    printf '%s\n' "$sink"
    ;;
  info)
    IFS= read -r sink < "$dir/default" || exit 1
    printf 'Server Name: mock\nDefault Sink: %s\n' "$sink"
    ;;
  get-sink-mute)
    sink="$2"
    case "$sink" in sink_a|sink_b) ;; *) exit 1 ;; esac
    if [ -f "$dir/mute_$sink" ]; then
      IFS= read -r muted < "$dir/mute_$sink" || exit 1
    else
      muted=0
    fi
    if [ "$muted" = "1" ]; then
      printf 'Mute: yes\n'
    else
      printf 'Mute: no\n'
    fi
    ;;
  set-sink-mute)
    if [ -f "$dir/fail_set" ]; then exit 1; fi
    sink="$2"
    value="$3"
    case "$sink" in sink_a|sink_b) ;; *) exit 1 ;; esac
    printf '%s\n' "$value" > "$dir/mute_$sink"
    ;;
  *) exit 2 ;;
esac
"#,
            dir = shell_quote(dir)
        )
    }

    fn setup_wpctl(tag: &str) -> TempDir {
        let temp = TempDir::new(tag);
        let dir = temp.path();
        write_state(dir, "default", "47");
        write_state(dir, "mute_47", "0");
        write_state(dir, "mute_99", "0");
        temp.write_script("wpctl", &wpctl_script(dir));
        temp
    }

    fn setup_pactl(tag: &str) -> TempDir {
        let temp = TempDir::new(tag);
        let dir = temp.path();
        write_state(dir, "default", "sink_a");
        write_state(dir, "mute_sink_a", "0");
        write_state(dir, "mute_sink_b", "0");
        temp.write_script("pactl", &pactl_script(dir));
        temp
    }

    #[test]
    fn parse_wpctl_and_pactl_outputs() {
        let inspect = "id 47, type PipeWire:Interface:Node\n  * node.name = \"alsa_output.main\"\n";
        assert_eq!(parse_wpctl_id(inspect).as_deref(), Some("47"));
        assert_eq!(
            parse_wpctl_node_name(inspect).as_deref(),
            Some("alsa_output.main")
        );
        assert_eq!(parse_wpctl_id("garbage"), None);
        assert_eq!(parse_wpctl_muted("Volume: 0.50 [MUTED]\n"), Some(true));
        assert_eq!(parse_wpctl_muted("Volume: 0.50\n"), Some(false));
        assert_eq!(parse_wpctl_muted("nonsense"), None);
        assert_eq!(parse_pactl_muted("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_muted("Mute: no\n"), Some(false));
        assert_eq!(parse_pactl_muted("nonsense"), None);
        assert_eq!(
            parse_pactl_default_sink("Server Name: mock\nDefault Sink: sink_a\n").as_deref(),
            Some("sink_a")
        );
    }

    #[test]
    fn wpctl_pins_default_sink_across_default_change() {
        let temp = setup_wpctl("wpctl-pin");
        let dir = temp.path();
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        assert_eq!(read_state(dir, "mute_47"), "1");
        assert_eq!(read_state(dir, "mute_99"), "0");

        write_state(dir, "default", "99");
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "0");
        assert_eq!(read_state(dir, "mute_99"), "0");

        let log = calls(dir);
        assert!(log.contains("inspect @DEFAULT_AUDIO_SINK@"));
        assert!(log.contains("set-mute 47 1"));
        assert!(log.contains("set-mute 47 0"));
        assert!(!log.contains("set-mute @DEFAULT_AUDIO_SINK@"));
    }

    #[test]
    fn wpctl_leaves_pre_muted_sink_untouched() {
        let temp = setup_wpctl("wpctl-premuted");
        let dir = temp.path();
        write_state(dir, "mute_47", "1");
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));

        assert!(!<Backend as super::super::Backend>::mute(&mut backend));
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "1");
        assert!(!calls(dir).contains("set-mute"));
    }

    #[test]
    fn transient_restore_failure_retries_the_pinned_sink() {
        let temp = setup_wpctl("restore-retry");
        let dir = temp.path();
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));
        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        write_state(dir, "fail_once", "1");
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "0");
        assert_eq!(calls(dir).matches("set-mute 47 0").count(), 2);
    }

    #[test]
    fn wpctl_failed_mute_is_not_restored() {
        let temp = setup_wpctl("wpctl-fail");
        let dir = temp.path();
        write_state(dir, "fail_set", "1");
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));

        assert!(!<Backend as super::super::Backend>::mute(&mut backend));
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "0");
        let log = calls(dir);
        assert!(log.contains("set-mute 47 1"));
        assert!(!log.contains("set-mute 47 0"));
    }

    #[test]
    fn wpctl_restore_after_verification_timeout_attempts_unmute() {
        let temp = setup_wpctl("wpctl-timeout-restore");
        let dir = temp.path();
        let mut backend = Backend::with_timeouts_for_test(
            dir.join("wpctl"),
            dir.join("missing-pactl"),
            Duration::from_millis(120),
            Duration::from_millis(400),
        );

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        write_state(dir, "hang_inspect_id", "1");
        let started = Instant::now();
        <Backend as super::super::Backend>::restore(&mut backend);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "restore exceeded its timeout budget"
        );
        assert_eq!(read_state(dir, "mute_47"), "0");
        assert!(calls(dir).contains("set-mute 47 0"));
    }

    #[test]
    fn wpctl_restore_is_bounded_when_commands_hang() {
        let temp = setup_wpctl("wpctl-timeout-bound");
        let dir = temp.path();
        let mut backend = Backend::with_timeouts_for_test(
            dir.join("wpctl"),
            dir.join("missing-pactl"),
            Duration::from_millis(120),
            Duration::from_millis(300),
        );

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        write_state(dir, "hang_inspect_id", "1");
        write_state(dir, "hang_set_mute", "1");
        let started = Instant::now();
        <Backend as super::super::Backend>::restore(&mut backend);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "restore took {elapsed:?}, exceeding its total budget"
        );
        assert!(calls(dir).contains("set-mute 47 0"));
        assert_eq!(read_state(dir, "mute_47"), "1");
    }

    #[test]
    #[ignore = "requires bwrap with only a virtual-Sink PipeWire/PulseAudio sink and KOVA_TEST_VIRTUAL_SINK=1"]
    fn real_isolated_wpctl_virtual_sink() {
        const SINK_NAME: &str = "virtual-Sink";
        if std::env::var("KOVA_TEST_VIRTUAL_SINK").ok().as_deref() != Some("1") {
            eprintln!(
                "skipping real virtual-sink test: set KOVA_TEST_VIRTUAL_SINK=1 inside the isolated session"
            );
            return;
        }

        let wpctl = Path::new("wpctl");
        let timeout = Duration::from_secs(2);
        let inspect = run_for(wpctl, &["inspect", "@DEFAULT_AUDIO_SINK@"], timeout)
            .expect("wpctl inspect @DEFAULT_AUDIO_SINK@ failed");
        let id = parse_wpctl_id(&inspect).expect("could not parse default sink id");
        let name = parse_wpctl_node_name(&inspect);
        assert_eq!(
            name.as_deref(),
            Some(SINK_NAME),
            "refusing to touch a sink whose node.name is not exactly {SINK_NAME}"
        );
        let initially_muted = run_for(wpctl, &["get-volume", &id], timeout)
            .ok()
            .and_then(|output| parse_wpctl_muted(&output));
        assert_eq!(
            initially_muted,
            Some(false),
            "isolated virtual sink must start unmuted"
        );

        let mut backend = Backend::with_timeouts_for_test(
            PathBuf::from("wpctl"),
            PathBuf::from("/nonexistent/kova-audio-control-pactl"),
            Duration::from_secs(2),
            Duration::from_secs(3),
        );
        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        let muted = run_for(wpctl, &["get-volume", &id], timeout)
            .ok()
            .and_then(|output| parse_wpctl_muted(&output));
        <Backend as super::super::Backend>::restore(&mut backend);
        let restored = run_for(wpctl, &["get-volume", &id], timeout)
            .ok()
            .and_then(|output| parse_wpctl_muted(&output));
        assert_eq!(
            muted,
            Some(true),
            "wpctl backend did not mute the virtual sink"
        );
        assert_eq!(
            restored,
            Some(false),
            "wpctl backend did not restore the virtual sink"
        );
    }

    #[test]
    fn wpctl_restore_after_verification_failure_attempts_unmute() {
        let temp = setup_wpctl("wpctl-verify-fail");
        let dir = temp.path();
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        write_state(dir, "fail_inspect", "1");
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "0");
        assert!(calls(dir).contains("set-mute 47 0"));
    }

    #[test]
    fn wpctl_missing_sink_on_restore_is_not_unmuted_by_default_alias() {
        let temp = setup_wpctl("wpctl-gone");
        let dir = temp.path();
        let mut backend = Backend::with_commands(dir.join("wpctl"), dir.join("missing-pactl"));

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        write_state(dir, "mute_47", "1");
        write_state(dir, "mute_99", "1");
        write_state(dir, "default", "99");
        // The original pinned sink disappears; the new default must stay muted.
        write_state(dir, "gone_47", "1");
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_47"), "1");
        assert_eq!(read_state(dir, "mute_99"), "1");
        assert!(calls(dir).contains("set-mute 47 0"));
    }

    #[test]
    fn pactl_fallback_pins_default_sink_across_default_change() {
        let temp = setup_pactl("pactl-pin");
        let dir = temp.path();
        let mut backend = Backend::with_commands(dir.join("missing-wpctl"), dir.join("pactl"));

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        assert_eq!(read_state(dir, "mute_sink_a"), "1");
        assert_eq!(read_state(dir, "mute_sink_b"), "0");

        write_state(dir, "default", "sink_b");
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_sink_a"), "0");
        assert_eq!(read_state(dir, "mute_sink_b"), "0");

        let log = calls(dir);
        assert!(log.contains("get-default-sink"));
        assert!(log.contains("set-sink-mute sink_a 1"));
        assert!(log.contains("set-sink-mute sink_a 0"));
        assert!(!log.contains("set-sink-mute @DEFAULT_SINK@"));
    }

    #[test]
    fn pactl_parses_info_when_get_default_sink_is_unsupported() {
        let temp = setup_pactl("pactl-info");
        let dir = temp.path();
        write_state(dir, "info_only", "1");
        let mut backend = Backend::with_commands(dir.join("missing-wpctl"), dir.join("pactl"));

        assert!(<Backend as super::super::Backend>::mute(&mut backend));
        assert_eq!(read_state(dir, "mute_sink_a"), "1");
        assert!(calls(dir).contains("info"));
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_sink_a"), "0");
    }

    #[test]
    fn pactl_leaves_pre_muted_sink_untouched() {
        let temp = setup_pactl("pactl-premuted");
        let dir = temp.path();
        write_state(dir, "mute_sink_a", "1");
        let mut backend = Backend::with_commands(dir.join("missing-wpctl"), dir.join("pactl"));

        assert!(!<Backend as super::super::Backend>::mute(&mut backend));
        <Backend as super::super::Backend>::restore(&mut backend);
        assert_eq!(read_state(dir, "mute_sink_a"), "1");
        assert!(!calls(dir).contains("set-sink-mute"));
    }

    #[test]
    fn missing_commands_fail_safely() {
        let temp = TempDir::new("missing-commands");
        let mut backend =
            Backend::with_commands(temp.path().join("no-wpctl"), temp.path().join("no-pactl"));
        assert!(!<Backend as super::super::Backend>::mute(&mut backend));
        <Backend as super::super::Backend>::restore(&mut backend);
    }

    #[test]
    fn control_drop_restores_mock_wpctl_sink_synchronously() {
        let temp = setup_wpctl("control-drop");
        let dir = temp.path();
        let wpctl = dir.join("wpctl");
        let pactl = dir.join("missing-pactl");
        let worker =
            crate::audio_control::spawn_worker(move || Backend::with_commands(wpctl, pactl))
                .unwrap();
        let mut control = AudioControl::from_worker(worker);

        control.set(true);
        control.set(true);
        wait_until(|| read_state(dir, "mute_47") == "1");
        drop(control);
        assert_eq!(read_state(dir, "mute_47"), "0");

        let log = calls(dir);
        assert_eq!(log.matches("set-mute 47 1").count(), 1);
        assert_eq!(log.matches("set-mute 47 0").count(), 1);
    }
}
