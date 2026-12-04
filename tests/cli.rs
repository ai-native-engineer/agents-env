//! End-to-end tests: every command runs the real binary in a sandbox HOME,
//! covering the guard bypass cases, masking, backups and mode switching.

use assert_cmd::Command;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const AI_MARKERS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "AI_AGENT",
    "CODEX_SANDBOX",
    "OPENCODE",
    "ANTIGRAVITY_CONVERSATION_ID",
    "AGENTS_ENV_AGENT_MODE",
];

#[cfg(unix)]
const AI_CLI_NAMES: &[&str] = &["grok", "codex", "opencode", "claude", "agy"];

const GLOBAL: &str = r#"# global store fixture
TAVILY_API_KEY="tvly-aaaa1111bbbb2222" # personal
GEMINI_API_KEY="gem-personal-XYZ12345" # personal
GEMINI_API_KEY="gem-work-ABC67890" # work account
PLAIN_PORT=8080
"#;

struct Sandbox {
    home: TempDir,
    cwd: TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        let home = TempDir::new().unwrap();
        let cwd = TempDir::new().unwrap();
        let store_dir = home.path().join(".config/agents-env");
        fs::create_dir_all(&store_dir).unwrap();
        fs::write(store_dir.join("global.env"), GLOBAL).unwrap();
        Sandbox { home, cwd }
    }

    fn global_path(&self) -> PathBuf {
        self.home.path().join(".config/agents-env/global.env")
    }

    /// Build a command with a clean environment. `agent` toggles agent mode.
    fn cmd(&self, agent: bool) -> Command {
        let mut c = Command::cargo_bin("agents-env").unwrap();
        c.env_clear();
        c.current_dir(self.cwd.path());
        for m in AI_MARKERS {
            c.env_remove(m);
        }
        c.env("HOME", self.home.path());
        c.env("PATH", std::env::var("PATH").unwrap());
        if agent {
            c.env("CLAUDECODE", "1");
        }
        c
    }

    /// Same clean environment as [`Sandbox::cmd`], for tests that need to hand
    /// the process a pty or pipes themselves.
    fn std_cmd(&self, agent: bool) -> std::process::Command {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_agents-env"));
        c.env_clear();
        c.current_dir(self.cwd.path());
        c.env("HOME", self.home.path());
        c.env("PATH", std::env::var("PATH").unwrap());
        if agent {
            c.env("CLAUDECODE", "1");
        }
        c
    }

    #[cfg(unix)]
    fn via_agent_cli(&self, name: &str, script: &str) -> std::process::Output {
        use std::os::unix::process::CommandExt;

        let mut command = std::process::Command::new("/bin/sh");
        command
            .env_clear()
            .arg0(name)
            .args(["-c", script, name, env!("CARGO_BIN_EXE_agents-env")])
            .current_dir(self.cwd.path())
            .env("HOME", self.home.path())
            .env("PATH", std::env::var("PATH").unwrap());
        for marker in AI_MARKERS {
            command.env_remove(marker);
        }
        command.output().unwrap()
    }

    fn local(&self, name: &str) -> String {
        fs::read_to_string(self.cwd.path().join(name)).unwrap()
    }
}

// ---------------------------------------------------------------- modes

#[test]
fn human_get_prints_value() {
    let sb = Sandbox::new();
    let out = sb.cmd(false).args(["get", "tavily"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("tvly-aaaa1111bbbb2222"));
}

#[test]
fn builtin_agent_markers_hide_get_values() {
    for marker in AI_MARKERS {
        let sb = Sandbox::new();
        let out = sb
            .cmd(false)
            .env(marker, "1")
            .args(["get", "tavily"])
            .assert()
            .success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        assert!(!stdout.contains("tvly-aaaa1111bbbb2222"), "marker={marker}");
        assert!(stdout.contains("TAVILY_API_KEY"), "marker={marker}");
        assert!(stdout.contains("[set,"), "marker={marker}");
    }
}

#[cfg(unix)]
#[test]
fn agent_cli_ancestors_enforce_agent_mode() {
    for name in AI_CLI_NAMES {
        let sb = Sandbox::new();
        let output = sb.via_agent_cli(name, "\"$1\" get tavily; status=$?; exit $status");
        assert!(output.status.success(), "name={name}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains("tvly-aaaa1111bbbb2222"), "name={name}");
        assert!(stdout.contains("[set,"), "name={name}");

        let output = sb.via_agent_cli(
            name,
            "\"$1\" run --no-mask TAVILY_API_KEY -- true; status=$?; exit $status",
        );
        assert_eq!(output.status.code(), Some(2), "name={name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("--no-mask is not allowed"), "name={name}");
    }
}

#[test]
fn config_extra_markers_trigger_agent_mode() {
    let sb = Sandbox::new();
    fs::write(
        sb.home.path().join(".config/agents-env/config"),
        "markers=MY_CUSTOM_AGENT\n",
    )
    .unwrap();
    let out = sb
        .cmd(false)
        .env("MY_CUSTOM_AGENT", "1")
        .args(["get", "tavily"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(!stdout.contains("tvly-aaaa1111bbbb2222"));
    assert!(stdout.contains("[set,"));
}

#[test]
fn ls_never_prints_values() {
    let sb = Sandbox::new();
    for agent in [false, true] {
        let out = sb.cmd(agent).arg("ls").assert().success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        assert!(!stdout.contains("tvly-"), "agent={agent}");
        assert!(stdout.contains("GEMINI_API_KEY"));
    }
}

// ---------------------------------------------------------------- get selector / --value

const WORK_KEY: &str = "gem-work-ABC67890";
const PERSONAL_KEY: &str = "gem-personal-XYZ12345";

#[test]
fn get_selector_with_tag_picks_one_entry_for_humans() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(false)
        .args(["get", "GEMINI_API_KEY@work"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains(WORK_KEY));
    assert!(!stdout.contains(PERSONAL_KEY));
}

#[test]
fn get_selector_never_prints_values_in_agent_mode() {
    for marker in AI_MARKERS {
        let sb = Sandbox::new();
        let out = sb
            .cmd(false)
            .env(marker, "1")
            .args(["get", "GEMINI_API_KEY@work"])
            .assert()
            .success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        assert!(!stdout.contains(WORK_KEY), "marker={marker}");
        assert!(!stdout.contains(PERSONAL_KEY), "marker={marker}");
        assert!(stdout.contains("GEMINI_API_KEY"), "marker={marker}");
        assert!(stdout.contains("[set, 17 chars]"), "marker={marker}");
    }
}

#[test]
fn get_selector_without_unique_match_fails_without_values() {
    let sb = Sandbox::new();
    for (selector, needle) in [
        ("GEMINI_API_KEY@nobody", "no entry matches"),
        ("NOPE_KEY@work", "no entry matches"),
        ("GEMINI_API_KEY@", "pick one with KEY@tag"),
    ] {
        let out = sb.cmd(false).args(["get", selector]).assert().code(2);
        let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
        let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
        assert!(stdout.is_empty(), "selector={selector}");
        assert!(stderr.contains(needle), "selector={selector}: {stderr}");
        for secret in [WORK_KEY, PERSONAL_KEY] {
            assert!(!stderr.contains(secret), "selector={selector}");
        }
    }
}

#[test]
fn get_plain_pattern_keeps_substring_search() {
    let sb = Sandbox::new();
    let out = sb.cmd(false).args(["get", "gemini"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains(WORK_KEY));
    assert!(stdout.contains(PERSONAL_KEY));
}

#[test]
fn get_value_prints_only_the_value_for_humans() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(false)
        .args(["get", "--value", "GEMINI_API_KEY@work"])
        .assert()
        .success();
    assert_eq!(out.get_output().stdout, format!("{WORK_KEY}\n").as_bytes());

    let out = sb
        .cmd(false)
        .args(["get", "--value", "TAVILY_API_KEY"])
        .assert()
        .success();
    assert_eq!(
        out.get_output().stdout,
        b"tvly-aaaa1111bbbb2222\n".as_slice()
    );
}

#[test]
fn get_value_requires_exactly_one_exact_key() {
    let sb = Sandbox::new();
    // Ambiguous duplicate: candidate tags are listed, never values.
    let out = sb
        .cmd(false)
        .args(["get", "--value", "GEMINI_API_KEY"])
        .assert()
        .code(2);
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stdout.is_empty());
    assert!(stderr.contains("pick one with KEY@tag"));
    assert!(!stderr.contains(WORK_KEY) && !stderr.contains(PERSONAL_KEY));
    // A substring is not an exact key: --value never guesses.
    let out = sb
        .cmd(false)
        .args(["get", "--value", "tavily"])
        .assert()
        .code(2);
    assert!(out.get_output().stdout.is_empty());
}

#[test]
fn get_value_is_refused_for_every_agent_marker() {
    for marker in AI_MARKERS {
        for selector in ["TAVILY_API_KEY", "GEMINI_API_KEY@work", "GEMINI_API_KEY"] {
            let sb = Sandbox::new();
            let out = sb
                .cmd(false)
                .env(marker, "1")
                .args(["get", "--value", selector])
                .assert()
                .code(2);
            let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
            let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
            assert!(stdout.is_empty(), "marker={marker} selector={selector}");
            assert!(stderr.contains("--value is not allowed in agent mode"));
            for secret in [WORK_KEY, PERSONAL_KEY, "tvly-aaaa1111bbbb2222"] {
                assert!(!stdout.contains(secret) && !stderr.contains(secret));
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn get_value_is_refused_under_agent_cli_ancestors() {
    for name in AI_CLI_NAMES {
        let sb = Sandbox::new();
        let output = sb.via_agent_cli(
            name,
            "\"$1\" get --value GEMINI_API_KEY@work; status=$?; exit $status",
        );
        assert_eq!(output.status.code(), Some(2), "name={name}");
        assert!(output.stdout.is_empty(), "name={name}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("--value is not allowed"), "name={name}");
    }
}

#[test]
fn get_value_is_refused_when_config_forces_agent_mode() {
    let sb = Sandbox::new();
    let config = sb.home.path().join(".config/agents-env/config");
    fs::write(&config, "agent_mode=always\n").unwrap();
    let out = sb
        .cmd(false)
        .args(["get", "--value", "TAVILY_API_KEY"])
        .assert()
        .code(2);
    assert!(out.get_output().stdout.is_empty());
}

// ---------------------------------------------------------------- run

#[test]
fn run_injects_env_and_masks_stdout() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args([
            "run",
            "TAVILY_API_KEY",
            "--",
            "sh",
            "-c",
            "echo token=$TAVILY_API_KEY",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("token=[masked:TAVILY_API_KEY]"));
    assert!(!stdout.contains("tvly-aaaa1111bbbb2222"));
}

#[test]
fn run_masks_stderr_and_other_global_values() {
    let sb = Sandbox::new();
    // Child echoes a DIFFERENT secret (work gemini key) to stderr: still masked,
    // because the whole global store is in the mask set.
    let out = sb
        .cmd(true)
        .args([
            "run",
            "TAVILY_API_KEY",
            "--",
            "sh",
            "-c",
            "echo leak=gem-work-ABC67890 1>&2",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(!stderr.contains("gem-work-ABC67890"));
    assert!(stderr.contains("[masked:GEMINI_API_KEY]"));
}

#[test]
fn local_run_still_masks_global_values() {
    let sb = Sandbox::new();
    fs::write(
        sb.cwd.path().join(".env"),
        "LOCAL_KEY=\"local-secret-123\"\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .args([
            "-l",
            "run",
            "LOCAL_KEY",
            "--",
            "sh",
            "-c",
            "echo leak=tvly-aaaa1111bbbb2222",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("leak=[masked:TAVILY_API_KEY]"));
    assert!(!stdout.contains("tvly-aaaa1111bbbb2222"));
}

#[test]
fn run_substitutes_argv_placeholders() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args([
            "run",
            "TAVILY_API_KEY",
            "--",
            "sh",
            "-c",
            r#"[ "$1" = "tvly-aaaa1111bbbb2222" ] && echo MATCH"#,
            "sh",
            "{{TAVILY_API_KEY}}",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("MATCH"));
}

#[test]
fn run_propagates_exit_code() {
    let sb = Sandbox::new();
    sb.cmd(true)
        .args(["run", "TAVILY_API_KEY", "--", "sh", "-c", "exit 7"])
        .assert()
        .code(7);
}

#[test]
fn spawn_failure_does_not_print_substituted_executable_secret() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args(["run", "TAVILY_API_KEY", "--", "{{TAVILY_API_KEY}}"])
        .assert()
        .code(127);
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        !stderr.contains("tvly-aaaa1111bbbb2222"),
        "spawn diagnostic leaked a fixture"
    );
}

#[test]
fn copy_refuses_when_git_cannot_be_executed() {
    let sb = Sandbox::new();
    git(sb.cwd.path(), &["init", "-q"]);
    sb.cmd(true)
        .env("PATH", sb.home.path().join("no-tools"))
        .args(["copy", "TAVILY_API_KEY", "--to", ".env"])
        .assert()
        .code(2);
    assert!(!sb.cwd.path().join(".env").exists());
}

#[test]
fn dangling_backup_symlink_never_receives_source_contents() {
    let sb = Sandbox::new();
    let outside = sb.cwd.path().join("outside.txt");
    fs::write(sb.cwd.path().join(".env"), "KEEP=fixture-private\n").unwrap();
    let date = std::process::Command::new("date")
        .arg("+%y%m%d")
        .output()
        .unwrap();
    let date = String::from_utf8(date.stdout).unwrap();
    let backup = sb.cwd.path().join(format!(".env.{}.bak", date.trim()));
    std::os::unix::fs::symlink(&outside, backup).unwrap();
    sb.cmd(true)
        .args(["set", "PORT", "8080"])
        .assert()
        .failure();
    assert!(!outside.exists());
    assert_eq!(sb.local(".env"), "KEEP=fixture-private\n");
}

#[test]
fn copy_checks_backup_gitignore_before_second_write() {
    let sb = Sandbox::new();
    git(sb.cwd.path(), &["init", "-q"]);
    fs::write(sb.cwd.path().join(".gitignore"), ".env\n").unwrap();
    sb.cmd(true)
        .args(["copy", "TAVILY_API_KEY"])
        .assert()
        .success();
    let original = sb.local(".env");
    sb.cmd(true)
        .args(["copy", "GEMINI_API_KEY@work"])
        .assert()
        .code(2);
    assert_eq!(sb.local(".env"), original);
    assert!(
        fs::read_dir(sb.cwd.path()).unwrap().all(|e| e
            .unwrap()
            .path()
            .extension()
            .is_none_or(|e| e != "bak"))
    );
    fs::write(sb.cwd.path().join(".gitignore"), ".env*\n").unwrap();
    sb.cmd(true)
        .args(["copy", "GEMINI_API_KEY@work"])
        .assert()
        .success();
}

#[test]
fn nonsecret_edit_also_protects_existing_secret_backup() {
    let sb = Sandbox::new();
    git(sb.cwd.path(), &["init", "-q"]);
    fs::write(sb.cwd.path().join(".gitignore"), ".env\n").unwrap();
    fs::write(sb.cwd.path().join(".env"), "KEY=fixture-existing-secret\n").unwrap();
    sb.cmd(true).args(["set", "PORT", "3000"]).assert().code(2);
    assert_eq!(sb.local(".env"), "KEY=fixture-existing-secret\n");
}

#[test]
fn config_defaults_do_not_require_a_secret_store() {
    let sb = Sandbox::new();
    fs::remove_file(sb.global_path()).unwrap();
    let out = sb.cmd(true).args(["config", "show"]).assert().success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    assert!(stdout.contains("global.env"));
    assert!(stdout.contains("auto"));
    assert!(stdout.contains("markers"));
}

#[test]
fn config_cannot_make_its_backup_the_secret_store() {
    let sb = Sandbox::new();
    sb.cmd(false)
        .args(["config", "set", "markers", "MY_AGENT"])
        .assert()
        .success();
    let date = std::process::Command::new("date")
        .arg("+%y%m%d")
        .output()
        .unwrap();
    let date = String::from_utf8(date.stdout).unwrap();
    let backup = format!("config.{}.bak", date.trim());
    sb.cmd(false)
        .args(["config", "set", "global_store", &backup])
        .assert()
        .code(3);
    assert_eq!(fs::read_to_string(sb.global_path()).unwrap(), GLOBAL);
    assert!(
        !sb.home
            .path()
            .join(".config/agents-env")
            .join(backup)
            .exists()
    );
}

#[test]
fn config_set_global_store_and_reset_are_cwd_independent() {
    let sb = Sandbox::new();
    let source = sb.home.path().join("custom store.env");
    fs::write(&source, "CUSTOM_KEY=fixture-custom-secret\n").unwrap();
    sb.cmd(false)
        .args(["config", "set", "global_store", "~/custom store.env"])
        .assert()
        .success();
    let out = sb.cmd(true).args(["get", "CUSTOM"]).assert().success();
    assert!(!String::from_utf8_lossy(&out.get_output().stdout).contains("fixture-custom-secret"));
    sb.cmd(false)
        .args(["config", "reset", "global_store"])
        .assert()
        .success();
    sb.cmd(true).args(["get", "TAVILY"]).assert().success();
    assert_eq!(
        fs::read_to_string(source).unwrap(),
        "CUSTOM_KEY=fixture-custom-secret\n"
    );
    assert_eq!(fs::read_to_string(sb.global_path()).unwrap(), GLOBAL);
}

#[test]
fn config_agent_mode_and_markers_cannot_disable_protection() {
    let sb = Sandbox::new();
    sb.cmd(false)
        .args(["config", "set", "markers", "MY_AGENT"])
        .assert()
        .success();
    sb.cmd(false)
        .env("MY_AGENT", "1")
        .args(["run", "--no-mask", "TAVILY_API_KEY", "--", "true"])
        .assert()
        .code(2);
    sb.cmd(true)
        .args(["config", "set", "global_store", "other.env"])
        .assert()
        .code(2);
    sb.cmd(false)
        .args(["config", "set", "agent_mode", "always"])
        .assert()
        .success();
    let out = sb.cmd(false).args(["get", "TAVILY"]).assert().success();
    assert!(!String::from_utf8_lossy(&out.get_output().stdout).contains("tvly-aaaa1111bbbb2222"));
    sb.cmd(false)
        .args(["run", "--no-mask", "TAVILY_API_KEY", "--", "true"])
        .assert()
        .code(2);
}

#[test]
fn invalid_config_fails_without_echoing_contents() {
    let sb = Sandbox::new();
    let path = sb.home.path().join(".config/agents-env/config");
    for text in [
        "unknown=fixture-secret-value\n",
        "markers=MY-AGENT\n",
        "agent_mode=never\n",
        "markers=A\nmarkers=B\n",
    ] {
        fs::write(&path, text).unwrap();
        let out = sb.cmd(false).args(["get", "TAVILY"]).assert().code(3);
        let output = out.get_output();
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-secret-value"));
    }
}

#[test]
fn missing_or_relative_home_fails_with_usage_error_not_panic() {
    let sb = Sandbox::new();
    sb.cmd(false)
        .env_remove("HOME")
        .args(["config", "show"])
        .assert()
        .code(3);
    sb.cmd(false)
        .env("HOME", "relative")
        .args(["config", "show"])
        .assert()
        .code(3);
    sb.cmd(false)
        .env_remove("HOME")
        .arg("--help")
        .assert()
        .success();
}

#[test]
fn xdg_fallback_preserves_legacy_store_configuration() {
    let sb = Sandbox::new();
    let xdg = sb.home.path().join("custom-config");
    let out = sb
        .cmd(true)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["config", "path"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("custom-config"));
    fs::write(
        sb.home.path().join(".config/agents-env/config"),
        "markers=MY_AGENT\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["get", "TAVILY"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stdout).contains("TAVILY_API_KEY"));
    fs::create_dir_all(xdg.join("agents-env")).unwrap();
    fs::write(xdg.join("agents-env/config"), "global_store=global.env\n").unwrap();
    fs::write(
        xdg.join("agents-env/global.env"),
        "XDG_KEY=fixture-xdg-secret\n",
    )
    .unwrap();
    sb.cmd(true)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["get", "XDG_KEY"])
        .assert()
        .success();
}

#[test]
fn run_restores_sigint_for_child() {
    let sb = Sandbox::new();
    sb.cmd(true)
        .args(["run", "TAVILY_API_KEY", "--", "sh", "-c", "kill -INT $$"])
        .assert()
        .code(130);
}

#[test]
fn run_ambiguous_selector_lists_tags_without_values() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args(["run", "GEMINI_API_KEY", "--", "true"])
        .assert()
        .code(2);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("GEMINI_API_KEY@"));
    assert!(!stderr.contains("gem-personal-XYZ12345"));
    assert!(!stderr.contains("gem-work-ABC67890"));
}

#[test]
fn run_missing_selector_suggests_safe_discovery() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args(["run", "NO_SUCH_KEY", "--", "true"])
        .assert()
        .code(2);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("agents-env ls NO_SUCH_KEY"));
    assert!(!stderr.contains("tvly-aaaa1111bbbb2222"));
}

#[test]
fn run_selector_with_tag_picks_account() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args([
            "run",
            "GEMINI_API_KEY@work",
            "--",
            "sh",
            "-c",
            r#"[ "$GEMINI_API_KEY" = "gem-work-ABC67890" ] && echo PICKED"#,
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("PICKED"));
}

#[test]
fn run_masks_short_secret() {
    // Regression: values < 6 bytes used to be dropped from the mask set, so a
    // short injected secret leaked. Injected values must always be masked.
    let sb = Sandbox::new();
    fs::write(
        sb.home.path().join(".config/agents-env/global.env"),
        "PIN=\"12345\" # personal\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .args(["run", "PIN", "--", "sh", "-c", "echo got=$PIN"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("got=[masked:PIN]"), "stdout was: {stdout}");
    assert!(!stdout.contains("12345"));
}

#[test]
fn run_empty_secret_does_not_expand_output() {
    let sb = Sandbox::new();
    fs::write(
        sb.home.path().join(".config/agents-env/global.env"),
        "EMPTY=\"\" # blank\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .args(["run", "EMPTY", "--", "sh", "-c", "printf ok"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert_eq!(stdout, "ok");
}

#[test]
fn run_masks_overlapping_secret_no_suffix_leak() {
    // A is a prefix of B; printing B must mask the whole thing, not leak B's tail.
    let sb = Sandbox::new();
    fs::write(
        sb.home.path().join(".config/agents-env/global.env"),
        "A=\"abcdefghij\" # one\nB=\"abcdefghijKLMNOP\" # two\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .args(["run", "B", "--", "sh", "-c", "echo v=$B"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(!stdout.contains("KLMNOP"), "suffix leaked: {stdout}");
    assert!(!stdout.contains("abcdefghij"));
}

#[test]
fn builtin_agent_markers_refuse_no_mask() {
    for marker in AI_MARKERS {
        let sb = Sandbox::new();
        sb.cmd(false)
            .env(marker, "1")
            .args(["run", "--no-mask", "TAVILY_API_KEY", "--", "true"])
            .assert()
            .code(2);
    }
}

#[test]
fn run_no_mask_allowed_for_humans() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(false)
        .args([
            "run",
            "--no-mask",
            "TAVILY_API_KEY",
            "--",
            "sh",
            "-c",
            "echo $TAVILY_API_KEY",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("tvly-aaaa1111bbbb2222"));
}

// ---------------------------------------------------------------- run --pty / --idle-flush

#[cfg(unix)]
mod pty_support {
    //! A minimal terminal emulator for tests: a pty whose slave side is handed
    //! to `agents-env` as its stdin/stdout/stderr, and whose master side the
    //! test reads from and types into.

    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    pub struct Terminal {
        pub master: File,
        pub slave: File,
    }

    impl Terminal {
        pub fn open(rows: u16, cols: u16) -> Terminal {
            let mut size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let (mut master, mut slave) = (-1, -1);
            let opened = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            };
            assert_eq!(opened, 0, "openpty failed");
            unsafe {
                let flags = libc::fcntl(master, libc::F_GETFL);
                libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            Terminal {
                master: unsafe { File::from_raw_fd(master) },
                slave: unsafe { File::from_raw_fd(slave) },
            }
        }

        /// Run `command` with this terminal as stdin, stdout and stderr.
        pub fn spawn(&self, command: &mut Command) -> Child {
            command
                .stdin(Stdio::from(self.slave.try_clone().unwrap()))
                .stdout(Stdio::from(self.slave.try_clone().unwrap()))
                .stderr(Stdio::from(self.slave.try_clone().unwrap()))
                .spawn()
                .unwrap()
        }

        pub fn resize(&self, rows: u16, cols: u16) {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
            assert_eq!(rc, 0);
        }

        pub fn type_bytes(&mut self, bytes: &[u8]) {
            self.master.write_all(bytes).unwrap();
        }

        /// Collect what the program printed until `stop` accepts it or the
        /// timeout passes.
        pub fn read_until(&mut self, timeout: Duration, stop: impl Fn(&str) -> bool) -> String {
            let deadline = Instant::now() + timeout;
            let mut out = Vec::new();
            let mut chunk = [0u8; 4096];
            while Instant::now() < deadline {
                match self.master.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
                if stop(&String::from_utf8_lossy(&out)) {
                    break;
                }
            }
            String::from_utf8_lossy(&out).into_owned()
        }

        /// Everything printed until the process exits (then a short drain).
        pub fn finish(&mut self, child: &mut Child, timeout: Duration) -> (String, ExitStatus) {
            let deadline = Instant::now() + timeout;
            let mut out = String::new();
            loop {
                out += &self.read_until(Duration::from_millis(50), |_| false);
                if let Some(status) = child.try_wait().unwrap() {
                    out += &self.read_until(Duration::from_millis(100), |_| false);
                    return (out, status);
                }
                assert!(
                    Instant::now() < deadline,
                    "child did not exit; output: {out:?}"
                );
            }
        }
    }
}

#[cfg(unix)]
fn pty_run(sb: &Sandbox, agent: bool, extra: &[&str], script: &str) -> std::process::Command {
    let mut command = sb.std_cmd(agent);
    command
        .arg("run")
        .args(extra)
        .args(["TAVILY_API_KEY", "--", "sh", "-c", script]);
    command
}

#[cfg(unix)]
#[test]
fn run_pty_gives_the_child_a_terminal_and_masks_every_stream() {
    use pty_support::Terminal;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let script = r#"[ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo TTY_OK
echo out=$TAVILY_API_KEY
echo err=$TAVILY_API_KEY >&2
echo dev=$TAVILY_API_KEY > /dev/tty"#;
    // Agent mode must still allow --pty, with strict masking.
    let mut child = term.spawn(&mut pty_run(&sb, true, &["--pty"], script));
    let (out, status) = term.finish(&mut child, Duration::from_secs(10));
    assert!(status.success(), "{out:?}");
    assert!(out.contains("TTY_OK"), "{out:?}");
    for stream in ["out=", "err=", "dev="] {
        assert!(
            out.contains(&format!("{stream}[masked:TAVILY_API_KEY]")),
            "{stream} not masked: {out:?}"
        );
    }
    assert!(!out.contains("tvly-aaaa1111bbbb2222"), "{out:?}");
}

#[cfg(unix)]
#[test]
fn run_pty_forwards_input_and_the_exit_code() {
    use pty_support::Terminal;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        false,
        &["--pty"],
        "echo READY; read x; echo got:$x; exit 7",
    ));
    let ready = term.read_until(Duration::from_secs(10), |o| o.contains("READY"));
    assert!(ready.contains("READY"), "{ready:?}");
    term.type_bytes(b"hello\r");
    let (out, status) = term.finish(&mut child, Duration::from_secs(10));
    assert!(out.contains("got:hello"), "{out:?}");
    assert_eq!(status.code(), Some(7));
}

#[cfg(unix)]
#[test]
fn run_pty_delivers_ctrl_c_to_the_child_not_the_wrapper() {
    use pty_support::Terminal;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        false,
        &["--pty"],
        r#"trap 'echo GOT_INT; exit 4' INT; echo READY; while :; do sleep 0.1; done"#,
    ));
    let ready = term.read_until(Duration::from_secs(10), |o| o.contains("READY"));
    assert!(ready.contains("READY"), "{ready:?}");
    term.type_bytes(&[0x03]);
    let (out, status) = term.finish(&mut child, Duration::from_secs(10));
    assert!(out.contains("GOT_INT"), "{out:?}");
    assert_eq!(status.code(), Some(4));
}

#[cfg(unix)]
#[test]
fn run_pty_follows_window_size_changes() {
    use pty_support::Terminal;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        false,
        &["--pty"],
        "stty size; echo FIRST; sleep 1.2; stty size",
    ));
    let first = term.read_until(Duration::from_secs(10), |o| o.contains("FIRST"));
    assert!(first.contains("24 80"), "{first:?}");
    term.resize(40, 100);
    let (rest, status) = term.finish(&mut child, Duration::from_secs(10));
    assert!(status.success());
    assert!(rest.contains("40 100"), "resize not delivered: {rest:?}");
}

#[cfg(unix)]
#[test]
fn run_pty_restores_the_terminal_mode_on_exit() {
    use pty_support::Terminal;
    use std::os::fd::AsRawFd;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let lflag = |term: &Terminal| {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::tcgetattr(term.slave.as_raw_fd(), &mut t) },
            0
        );
        t.c_lflag & (libc::ICANON | libc::ECHO)
    };
    let before = lflag(&term);
    assert_eq!(before, libc::ICANON | libc::ECHO);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        false,
        &["--pty"],
        "echo READY; sleep 0.5",
    ));
    let ready = term.read_until(Duration::from_secs(10), |o| o.contains("READY"));
    assert!(ready.contains("READY"), "{ready:?}");
    assert_eq!(
        lflag(&term),
        0,
        "terminal should be raw while the child runs"
    );
    term.finish(&mut child, Duration::from_secs(10));
    assert_eq!(lflag(&term), before, "terminal mode was not restored");
}

#[cfg(unix)]
#[test]
fn run_pty_exits_even_when_the_terminal_stops_reading() {
    use pty_support::Terminal;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        false,
        &["--pty"],
        "echo READY; sleep 0.5; echo LATE",
    ));
    let ready = term.read_until(Duration::from_secs(10), |o| o.contains("READY"));
    assert!(ready.contains("READY"), "{ready:?}");
    // From here on nobody reads the terminal, like a frozen terminal window.
    // Restoring the terminal mode must not wait for output to be consumed.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().ok();
            panic!("agents-env hung restoring the terminal mode");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
}

#[test]
fn run_pty_falls_back_to_pipes_without_a_terminal() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args([
            "run",
            "--pty",
            "TAVILY_API_KEY",
            "--",
            "sh",
            "-c",
            "[ -t 1 ] && echo TTY || echo PIPE; echo $TAVILY_API_KEY",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("PIPE"), "{stdout:?}");
    assert!(stdout.contains("[masked:TAVILY_API_KEY]"), "{stdout:?}");
    assert!(!stdout.contains("tvly-aaaa1111bbbb2222"));
}

#[cfg(unix)]
#[test]
fn run_pty_masks_a_secret_split_across_a_pause_without_idle_flush() {
    use pty_support::Terminal;
    use std::time::Duration;
    let sb = Sandbox::new();
    let mut term = Terminal::open(24, 80);
    let mut child = term.spawn(&mut pty_run(
        &sb,
        true,
        &["--pty"],
        r#"printf 'tvly-aaaa'; sleep 0.6; printf '1111bbbb2222\n'"#,
    ));
    let (out, status) = term.finish(&mut child, Duration::from_secs(10));
    assert!(status.success());
    assert!(out.contains("[masked:TAVILY_API_KEY]"), "{out:?}");
    assert!(!out.contains("tvly"), "fragment leaked: {out:?}");
}

#[cfg(unix)]
#[test]
fn run_idle_flush_releases_a_held_back_tail_for_humans_only_when_asked() {
    use pty_support::Terminal;
    use std::time::Duration;
    // "plain-t": the trailing "t" begins the stored value `tvly-...`, so the
    // masker holds it back until more output decides what it is.
    let script = "printf 'plain-t'; sleep 1.5; echo END";
    for (flags, expect_tail) in [
        (vec!["--pty"], false),
        (vec!["--pty", "--idle-flush", "80"], true),
    ] {
        let sb = Sandbox::new();
        let mut term = Terminal::open(24, 80);
        let mut child = term.spawn(&mut pty_run(&sb, false, &flags, script));
        let early = term.read_until(Duration::from_millis(900), |o| o.contains("plain-t"));
        assert!(early.contains("plain-"), "{flags:?}: {early:?}");
        assert_eq!(
            early.contains("plain-t"),
            expect_tail,
            "{flags:?}: early output {early:?}"
        );
        let (rest, status) = term.finish(&mut child, Duration::from_secs(10));
        assert!(status.success());
        assert!((early + &rest).contains("plain-tEND"), "{flags:?}");
    }
}

#[cfg(unix)]
#[test]
fn run_idle_flush_also_works_on_pipes() {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    let sb = Sandbox::new();
    let mut command = pty_run(
        &sb,
        false,
        &["--idle-flush", "80"],
        "printf 'plain-t'; sleep 1.5; echo END",
    );
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut byte = [0u8; 1];
        while let Ok(1) = stdout.read(&mut byte) {
            if sender.send((Instant::now(), byte[0])).is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    let mut seen = Vec::new();
    while let Ok((at, byte)) = receiver.recv_timeout(Duration::from_millis(900)) {
        if at.duration_since(started) > Duration::from_millis(900) {
            break;
        }
        seen.push(byte);
    }
    assert_eq!(String::from_utf8_lossy(&seen), "plain-t");
    child.kill().ok();
    child.wait().ok();
}

#[test]
fn builtin_agent_markers_refuse_idle_flush() {
    for marker in AI_MARKERS {
        let sb = Sandbox::new();
        let out = sb
            .cmd(false)
            .env(marker, "1")
            .args(["run", "--idle-flush", "50", "TAVILY_API_KEY", "--", "true"])
            .assert()
            .code(2);
        let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
        assert!(
            stderr.contains("--idle-flush is not allowed in agent mode"),
            "marker={marker}"
        );
    }
}

#[cfg(unix)]
#[test]
fn agent_cli_ancestors_and_forced_agent_mode_refuse_idle_flush() {
    for name in AI_CLI_NAMES {
        let sb = Sandbox::new();
        let output = sb.via_agent_cli(
            name,
            "\"$1\" run --idle-flush 50 TAVILY_API_KEY -- true; status=$?; exit $status",
        );
        assert_eq!(output.status.code(), Some(2), "name={name}");
    }
    let sb = Sandbox::new();
    fs::write(
        sb.home.path().join(".config/agents-env/config"),
        "agent_mode=always\n",
    )
    .unwrap();
    sb.cmd(false)
        .args(["run", "--idle-flush", "50", "TAVILY_API_KEY", "--", "true"])
        .assert()
        .code(2);
}

#[test]
fn idle_flush_rejects_zero_and_absurd_values() {
    let sb = Sandbox::new();
    for value in ["0", "60001", "abc"] {
        sb.cmd(false)
            .args(["run", "--idle-flush", value, "TAVILY_API_KEY", "--", "true"])
            .assert()
            .code(2);
    }
}

// ---------------------------------------------------------------- copy / set

#[test]
fn copy_writes_value_without_printing_it() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args(["copy", "GEMINI_API_KEY@work", "--to", ".env.local"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(!stdout.contains("gem-work-ABC67890"));
    assert!(!stderr.contains("gem-work-ABC67890"));
    assert!(stdout.contains("copied GEMINI_API_KEY"));
    let content = sb.local(".env.local");
    assert!(content.contains("GEMINI_API_KEY=\"gem-work-ABC67890\""));
    assert!(
        content.contains("# work account"),
        "tag comment travels along"
    );
}

#[test]
fn copy_as_renames_key() {
    let sb = Sandbox::new();
    sb.cmd(true)
        .args([
            "copy",
            "GEMINI_API_KEY@work",
            "--to",
            ".env.local",
            "--as",
            "GOOGLE_KEY",
        ])
        .assert()
        .success();
    assert!(
        sb.local(".env.local")
            .contains("GOOGLE_KEY=\"gem-work-ABC67890\"")
    );
}

#[test]
fn set_updates_in_place_preserving_other_lines() {
    let sb = Sandbox::new();
    fs::write(
        sb.cwd.path().join(".env"),
        "# header\nA=\"old\" # tag\nB=keep\n",
    )
    .unwrap();
    sb.cmd(true).args(["set", "A", "new"]).assert().success();
    assert_eq!(sb.local(".env"), "# header\nA=\"new\" # tag\nB=keep\n");
}

#[test]
fn set_refuses_duplicate_key_in_target() {
    let sb = Sandbox::new();
    fs::write(sb.cwd.path().join(".env"), "A=1\nA=2\n").unwrap();
    sb.cmd(true).args(["set", "A", "3"]).assert().code(2);
    assert_eq!(sb.local(".env"), "A=1\nA=2\n");
}

#[test]
fn set_warns_on_credential_looking_value() {
    let sb = Sandbox::new();
    let out = sb
        .cmd(true)
        .args(["set", "K", "sk-abcdef123456"])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("looks like a credential"));
}

#[test]
fn writes_reject_invalid_keys_without_touching_target() {
    let sb = Sandbox::new();
    for bad in ["BAD=KEY", "BAD\nINJECTED", "1BAD"] {
        sb.cmd(true).args(["set", bad, "value"]).assert().code(3);
        assert!(!sb.cwd.path().join(".env").exists(), "bad key: {bad:?}");
    }

    sb.cmd(true)
        .args([
            "copy",
            "TAVILY_API_KEY",
            "--as",
            "BAD=KEY",
            "--to",
            ".env.local",
        ])
        .assert()
        .code(3);
    assert!(!sb.cwd.path().join(".env.local").exists());
}

// ---------------------------------------------------------------- backups

#[test]
fn backup_is_first_wins_per_day() {
    let sb = Sandbox::new();
    sb.cmd(true).args(["set", "K", "v1"]).assert().success(); // create — no backup
    sb.cmd(true).args(["set", "K", "v2"]).assert().success(); // backup of v1
    sb.cmd(true).args(["set", "K", "v3"]).assert().success(); // backup stays v1
    let baks: Vec<_> = fs::read_dir(sb.cwd.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".bak"))
        .collect();
    assert_eq!(baks.len(), 1, "exactly one backup: {baks:?}");
    assert!(
        baks[0].starts_with(".env."),
        "covered by .env* patterns: {}",
        baks[0]
    );
    let bak_content = sb.local(&baks[0]);
    assert!(
        bak_content.contains("v1"),
        "first-wins keeps day-start state"
    );
    assert!(!bak_content.contains("v2"));
}

// ---------------------------------------------------------------- write guards

#[test]
fn guard_rejects_path_separators_and_non_env_names() {
    let sb = Sandbox::new();
    sb.cmd(true)
        .args(["set", "K", "v", "--to", "../evil.env"])
        .assert()
        .code(2);
    sb.cmd(true)
        .args(["set", "K", "v", "--to", "/tmp/.env"])
        .assert()
        .code(2);
    sb.cmd(true)
        .args(["set", "K", "v", "--to", "notenv"])
        .assert()
        .code(2);
    sb.cmd(true)
        .args(["set", "K", "v", "--to", ".env.260101.bak"])
        .assert()
        .code(2);
}

#[test]
fn guard_rejects_symlink_target() {
    let sb = Sandbox::new();
    let other = sb.cwd.path().join("other.txt");
    fs::write(&other, "x").unwrap();
    std::os::unix::fs::symlink(&other, sb.cwd.path().join(".env")).unwrap();
    sb.cmd(true).args(["set", "K", "v"]).assert().code(2);
    assert_eq!(fs::read_to_string(&other).unwrap(), "x");
}

#[test]
fn guard_rejects_hardlinked_target() {
    let sb = Sandbox::new();
    let env = sb.cwd.path().join(".env");
    fs::write(&env, "A=1\n").unwrap();
    fs::hard_link(&env, sb.cwd.path().join(".env.alias")).unwrap();
    sb.cmd(true).args(["set", "K", "v"]).assert().code(2);
}

#[test]
fn guard_rejects_writes_in_global_store_directory() {
    let sb = Sandbox::new();
    let store_dir = sb.home.path().join(".config/agents-env");
    let mut c = sb.cmd(true);
    c.current_dir(&store_dir);
    c.args(["set", "K", "v", "--to", ".env.local"])
        .assert()
        .code(2);
}

#[test]
fn guard_rejects_writes_in_global_store_subdirectory() {
    let sb = Sandbox::new();
    let nested = sb.home.path().join(".config/agents-env/nested");
    fs::create_dir_all(&nested).unwrap();
    let mut c = sb.cmd(true);
    c.current_dir(&nested);
    c.args(["set", "K", "v", "--to", ".env.local"])
        .assert()
        .code(2);
}

#[test]
fn guard_global_store_is_unreachable_even_via_symlink_name() {
    let sb = Sandbox::new();
    // a local symlink pointing at the global store
    std::os::unix::fs::symlink(sb.global_path(), sb.cwd.path().join(".env.g")).unwrap();
    sb.cmd(true)
        .args(["set", "K", "v", "--to", ".env.g"])
        .assert()
        .code(2);
    assert_eq!(fs::read_to_string(sb.global_path()).unwrap(), GLOBAL);
}

// ---------------------------------------------------------------- git gate

fn git(cwd: &Path, args: &[&str]) {
    let st = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "git {args:?} failed");
}

#[test]
fn copy_refuses_non_gitignored_target_then_accepts_after_fix() {
    let sb = Sandbox::new();
    git(sb.cwd.path(), &["init", "-q"]);
    sb.cmd(true)
        .args(["copy", "TAVILY_API_KEY", "--to", ".env"])
        .assert()
        .code(2);
    assert!(!sb.cwd.path().join(".env").exists());

    fs::write(sb.cwd.path().join(".gitignore"), ".env*\n").unwrap();
    sb.cmd(true)
        .args(["copy", "TAVILY_API_KEY", "--to", ".env"])
        .assert()
        .success();
    assert!(sb.local(".env").contains("tvly-aaaa1111bbbb2222"));
}

#[test]
fn copy_refuses_git_tracked_target() {
    let sb = Sandbox::new();
    git(sb.cwd.path(), &["init", "-q"]);
    fs::write(sb.cwd.path().join(".env"), "A=1\n").unwrap();
    git(sb.cwd.path(), &["add", "-f", ".env"]);
    sb.cmd(true)
        .args(["copy", "TAVILY_API_KEY", "--to", ".env"])
        .assert()
        .code(2);
    assert_eq!(sb.local(".env"), "A=1\n");
}

// ---------------------------------------------------------------- edit

#[test]
fn edit_refused_in_agent_mode_and_non_tty() {
    let sb = Sandbox::new();
    sb.cmd(true).arg("edit").assert().code(2);
    // human mode but stdin/stdout are pipes -> still refused
    sb.cmd(false)
        .env("EDITOR", "cat")
        .arg("edit")
        .assert()
        .code(2);
    assert_eq!(fs::read_to_string(sb.global_path()).unwrap(), GLOBAL);
}

#[test]
fn doctor_reports_parse_failures_without_printing_source() {
    let sb = Sandbox::new();
    for (source, reason) in [
        (
            "PRIVATE_KEY =fixture-sensitive-value\n",
            "whitespace between a variable name and '='",
        ),
        (
            "PRIVATE_KEY=\"fixture-sensitive-value\n",
            "unterminated double-quoted value",
        ),
        (
            "PRIVATE_KEY='fixture-sensitive-value\n",
            "unterminated single-quoted value",
        ),
        (
            "PRIVATE_KEY=\"fixture-sensitive-value\" trailing\n",
            "unexpected characters after a quoted value",
        ),
        ("PRIVATE_KEY=fixture-sensitive-value\0\n", "NUL bytes"),
    ] {
        fs::write(sb.global_path(), format!("# header\n{source}")).unwrap();
        let result = sb.cmd(true).arg("doctor").assert().code(1);
        let text = String::from_utf8_lossy(&result.get_output().stdout);
        assert!(text.contains("line 2 is not parseable"));
        assert!(text.contains(reason));
        assert!(!text.contains("PRIVATE_KEY"));
        assert!(!text.contains("fixture-sensitive-value"));
        assert!(!text.contains("ok: no warnings"));
        assert_eq!(
            fs::read_to_string(sb.global_path()).unwrap(),
            format!("# header\n{source}")
        );
    }
}

#[test]
fn doctor_reports_invalid_utf8_without_printing_bytes() {
    let sb = Sandbox::new();
    let original = b"PRIVATE_KEY=fixture-sensitive-value\xff\n";
    fs::write(sb.global_path(), original).unwrap();
    let result = sb.cmd(true).arg("doctor").assert().code(1);
    let text = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(text.contains("cannot read global store as UTF-8"));
    assert!(!text.contains("PRIVATE_KEY"));
    assert!(!text.contains("fixture-sensitive-value"));
    assert_eq!(fs::read(sb.global_path()).unwrap(), original);
}

// ---------------------------------------------------------------- local scope

#[test]
fn local_scope_reads_named_file() {
    let sb = Sandbox::new();
    fs::write(
        sb.cwd.path().join(".env.production"),
        "DB_URL=\"postgres://x:hunter2secret@h/db\"\n",
    )
    .unwrap();
    let out = sb
        .cmd(true)
        .args(["-f", ".env.production", "get", "DB"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("DB_URL"));
    assert!(!stdout.contains("hunter2secret"));
}
