use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use super::*;
use crate::runs::cli::ShortId;
use crate::domain::RunFailure;
use crate::runs::rig::{ready, Rig};
use crate::runs::toolchain::Toolchain;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gossamr-control-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// The script Open in Terminal writes, with no take back to guard against.
fn write_attach_file(dir: &Path, login: Option<&ProviderEnv>, program: &Path, worktree: &Path, words: &[String]) -> Result<PathBuf> {
    write_attach_guarded(dir, login, program, worktree, words, None)
}

#[tokio::test]
async fn stop_cancels_a_queued_run_that_has_no_session_without_asking_anything() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    let cancelled = rig.svc.stop(&queued.id).await.unwrap();
    assert_eq!((cancelled.state, cancelled.error.as_deref(), cancelled.harness_session.is_none()), (RunState::Stopped, Some(NOT_STARTED), true));
    assert!(cancelled.ended_at.is_some());
    assert_eq!(rig.get(&queued).await.state, RunState::Stopped);
    assert!(rig.svc.start_now(&queued.id).await.is_err(), "a cancelled run never starts");
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty());
    assert!(rig.cli.0.lock().unwrap().stops.is_empty());
}

#[tokio::test]
async fn a_run_an_earlier_release_started_is_neither_stopped_nor_opened_in_terminal_by_the_old_path() {
    let rig = ready().await;
    let run = rig.set(&rig.queued(1).await, |r| {
        r.state = RunState::Working;
        r.short_id = ShortId::parse("0123abcd");
    })
    .await;
    assert!(rig.svc.stop(&run.id).await.unwrap_err().to_string().contains("no session to stop"));
    assert!(rig.svc.attach(&run.id).await.unwrap_err().to_string().contains("no session to open"));
    assert!(rig.cli.0.lock().unwrap().stops.is_empty() && rig.opened.0.lock().unwrap().is_empty());
}

fn attach_words(id: &ShortId) -> Vec<String> {
    vec!["--resume".into(), id.to_string()]
}

fn ids() -> (ShortId, PathBuf) {
    (ShortId::parse("1a2b3c4d").unwrap(), PathBuf::from("/opt/fake/bin/claude"))
}

#[test]
fn the_terminal_file_is_exactly_three_lines_and_private() {
    let dir = tmp("attach-file");
    let (id, claude) = ids();
    let worktree = Path::new("/Users/me/My Code/webshop/.claude/worktrees/ce-1-fix-cart-0a1b");
    let file = write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    assert_eq!(file.parent(), Some(dir.as_path()));
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("1a2b3c4d-") && name.ends_with(".command"), "{name}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#!/bin/zsh\ncd '/Users/me/My Code/webshop/.claude/worktrees/ce-1-fix-cart-0a1b'\nexec '/opt/fake/bin/claude' --resume 1a2b3c4d\n"
    );
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fix_file_clears_the_gh_overrides_before_it_runs_the_command() {
    let dir = tmp("fix-file");
    let file = write_fix_file(&dir, "gh auth login -h github.com").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "#!/bin/zsh\nunset GH_TOKEN GITHUB_TOKEN GH_HOST\ngh auth login -h github.com\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_path_that_could_reach_the_shell_is_refused_and_nothing_is_written() {
    let dir = tmp("attach-hostile");
    let (id, claude) = ids();
    for bad in [
        "/work/it's",
        "/work/line\nbreak",
        "/work/carriage\rreturn",
        "/work/nul\0byte",
        "/work/tab\there",
        "relative/path",
        "",
        "/work/'; touch /tmp/pwned; echo '",
        "/work/esc\u{1b}[31m",
    ] {
        let refused = write_attach_file(&dir, None, &claude, Path::new(bad), &attach_words(&id));
        assert!(refused.is_err(), "{bad:?}");
        let refused = write_attach_file(&dir, None, Path::new(bad), Path::new("/work/ok"), &attach_words(&id));
        assert!(refused.is_err(), "{bad:?} as the claude path");
    }
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()));
}

#[test]
fn spaces_dollars_and_backticks_stay_inert_inside_single_quotes() {
    let dir = tmp("attach-inert");
    let (id, claude) = ids();
    let worktree = "/work/with space/$(touch /tmp/pwned)/`id`/${HOME}/a\"b/c\\d";
    let file = write_attach_file(&dir, None, &claude, Path::new(worktree), &attach_words(&id)).unwrap();
    let script = std::fs::read_to_string(&file).unwrap();
    assert_eq!(script.lines().nth(1).unwrap(), format!("cd '{worktree}'"));

    // The shell reads the quoted text back as the same path and runs nothing in it.
    let echoed = std::process::Command::new("/bin/zsh").arg("-c").arg(format!("printf %s '{worktree}'")).output().unwrap();
    assert_eq!(String::from_utf8(echoed.stdout).unwrap(), worktree);
    assert!(!Path::new("/tmp/pwned").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_session_id_that_is_not_eight_hex_never_gets_a_file() {
    // The type refuses it first; the writer checks again, so a loosened type couldn't let one through.
    for bad in ["../../x", "1A2B3C4D", "1a2b3c4", "1a2b3c4d; ls"] {
        assert!(ShortId::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn terminal_is_opened_with_the_file_as_its_own_argument() {
    let file = Path::new("/data/attach/1a2b3c4d.command");
    assert_eq!(open_args(file, TerminalChoice::Terminal), [OsString::from("-a"), "Terminal".into(), file.as_os_str().to_owned()]);
}

#[tokio::test]
async fn a_fix_opens_in_the_terminal_the_person_chose_from_a_private_script_with_no_apple_events() {
    let rig = ready().await;
    rig.svc.set_settings(crate::config::AgentSettings { terminal: TerminalChoice::ITerm, ..Default::default() }).unwrap();
    rig.svc.open_fix("gh auth login -h github.com").unwrap();
    let opened = rig.opened.0.lock().unwrap().clone();
    assert_eq!(*rig.opened.1.lock().unwrap(), [TerminalChoice::ITerm]);
    assert_eq!(opened.len(), 1);
    assert_eq!(std::fs::read_to_string(&opened[0]).unwrap(), "#!/bin/zsh\nunset GH_TOKEN GITHUB_TOKEN GH_HOST\ngh auth login -h github.com\n");
    assert_eq!(std::fs::metadata(&opened[0]).unwrap().permissions().mode() & 0o777, 0o700);
}

#[tokio::test]
async fn a_fix_with_anything_but_plain_words_is_never_written_or_opened() {
    let rig = ready().await;
    for bad in ["", "  ", "gh auth login -h x; rm -rf ~", "gh auth login -h $(id)", "gh auth login -h `id`", "gh -h 'x'", "gh\nrm x", "gh auth login -h a|b", "gh auth login -h a&b", "gh -h a>b"] {
        assert!(rig.svc.open_fix(bad).is_err(), "{bad:?}");
    }
    assert!(rig.opened.0.lock().unwrap().is_empty());
}

#[test]
fn old_attach_files_are_removed_and_recent_ones_and_other_files_stay() {
    let dir = tmp("attach-clean");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["old.command", "new.command", "notes.txt"] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60);
    for name in ["old.command", "notes.txt"] {
        std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(long_ago).unwrap();
    }
    clean_attach_dir(&dir, Duration::from_secs(24 * 60 * 60));
    assert!(!dir.join("old.command").exists());
    assert!(dir.join("new.command").exists() && dir.join("notes.txt").exists());
    clean_attach_dir(&dir.join("missing"), Duration::ZERO);
    let _ = std::fs::remove_dir_all(dir);
}

fn home(tag: &str) -> PathBuf {
    let home = tmp(&format!("home-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    home.canonicalize().unwrap()
}

fn clone_in(home: &Path, name: &str) -> PathBuf {
    let clone = home.join(name);
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    clone.canonicalize().unwrap()
}

#[test]
fn the_sign_in_file_is_exactly_three_lines_named_by_a_digest_and_private() {
    let (dir, home) = (tmp("signin-file"), home("file"));
    let clone = clone_in(&home, "My Code");
    let claude = Path::new("/opt/fake/bin/claude");
    let script = format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude'\n", clone.display());
    let file = write_sign_in_file(&dir, None, claude, &[], &clone, Some(&home)).unwrap();
    let name = file.file_name().unwrap().to_str().unwrap().to_owned();
    let digest = name.strip_prefix("signin-").and_then(|n| n.strip_suffix(".command")).unwrap();
    assert!(digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), script);
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(write_sign_in_file(&dir, None, claude, &[], &clone, Some(&home)).unwrap(), file, "writing again replaces it");
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn zsh_reads_a_hostile_but_quotable_folder_back_as_the_same_path_and_runs_nothing_in_it() {
    let (dir, home) = (tmp("trust-zsh"), home("zsh"));
    let clone = clone_in(&home, "with space/$(touch pwned)/`id`/${HOME}/a\"b/c\\d/*?[x]");
    let bin = home.join("fake-claude");
    std::fs::write(&bin, "#!/bin/zsh\nprint -rn -- \"$PWD|$#\" > \"$GOSSAMR_OUT\"\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = write_sign_in_file(&dir, None, &bin, &[], &clone, Some(&home)).unwrap();

    let out = home.join("out.txt");
    let status = std::process::Command::new("/bin/zsh").arg(&file).env("GOSSAMR_OUT", &out).status().unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("{}|0", clone.display()), "claude runs in the folder with no arguments");
    assert!(!clone.join("pwned").exists() && !Path::new("pwned").exists());
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_folder_that_is_not_a_plain_clone_inside_home_gets_no_file() {
    let (dir, home) = (tmp("trust-refuse"), home("refuse"));
    let outside = tmp("trust-outside");
    std::fs::create_dir_all(outside.join("repo/.git")).unwrap();
    let outside = outside.canonicalize().unwrap().join("repo");
    let real = clone_in(&home, "real");
    std::os::unix::fs::symlink(&real, home.join("link")).unwrap();
    std::fs::create_dir_all(home.join("plain")).unwrap();
    let quoted = clone_in(&home, "it's");
    let newline = clone_in(&home, "line\nbreak");
    let escape = clone_in(&home, "esc\u{1b}[31m");
    let claude = Path::new("/opt/fake/bin/claude");
    let cases: [(&Path, &str); 9] = [
        (&quoted, "a single quote"),
        (&newline, "a newline"),
        (&escape, "a control character"),
        (&outside, "outside home"),
        (&home, "home itself"),
        (&home.join("link"), "a symlink"),
        (&home.join("plain"), "not a clone"),
        (&home.join("missing"), "missing"),
        (Path::new("relative/path"), "relative"),
    ];
    for (folder, why) in cases {
        assert!(write_sign_in_file(&dir, None, claude, &[], folder, Some(&home)).is_err(), "{why}");
    }
    assert!(write_sign_in_file(&dir, None, claude, &[], &real, None).is_err(), "no home to compare with");
    assert!(write_sign_in_file(&dir, None, Path::new("/opt/it's/claude"), &[], &real, Some(&home)).is_err(), "a hostile claude path");
    assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none(), "nothing was written");
    let _ = std::fs::remove_dir_all(outside.parent().unwrap());
    let _ = std::fs::remove_dir_all(home);
}

/// A run that failed because its login isn't signed in.
async fn signed_out(rig: &Rig, n: u32) -> Run {
    rig.set(&rig.queued(n).await, |r| {
        r.state = RunState::Failed;
        r.failure = Some(RunFailure::NotSignedIn);
    })
    .await
}

fn nothing_opened(rig: &Rig) {
    assert!(rig.opened.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sign_in_opens_terminal_in_the_clone_of_the_stored_run_only_for_a_run_that_failed_signed_out() {
    let rig = ready().await;
    let mut n = 1;
    for (state, failure) in [
        (RunState::Queued, Some(RunFailure::NotSignedIn)),
        (RunState::Working, Some(RunFailure::NotSignedIn)),
        (RunState::Done, Some(RunFailure::NotSignedIn)),
        (RunState::Failed, None),
        (RunState::Failed, Some(RunFailure::Other)),
        (RunState::Failed, Some(RunFailure::UntrustedFolder { path: rig.clone.clone() })),
        (RunState::Failed, Some(RunFailure::ClaudeMissing)),
        (RunState::Failed, Some(RunFailure::Interrupted)),
    ] {
        n += 1;
        let run = rig.set(&rig.queued(n).await, |r| (r.state, r.failure) = (state, failure.clone())).await;
        assert!(rig.svc.open_sign_in(&run.id).await.is_err(), "{state:?} {failure:?}");
    }
    nothing_opened(&rig);
    let run = signed_out(&rig, 1).await;
    rig.svc.open_sign_in(&run.id).await.unwrap();
    let file = rig.opened.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude'\n", rig.clone.display()));
    assert!(rig.svc.open_sign_in("no-such-run").await.is_err());
}

#[tokio::test]
async fn the_folder_comes_from_the_stored_spec_and_a_hostile_one_is_refused() {
    let rig = ready().await;
    let run = signed_out(&rig, 1).await;
    let home = rig.fx.home.canonicalize().unwrap();
    let outside = tmp("signin-svc-outside");
    std::fs::create_dir_all(outside.join(".git")).unwrap();
    let link = home.join("link");
    std::os::unix::fs::symlink(&rig.clone, &link).unwrap();
    std::fs::create_dir_all(home.join("not-a-clone")).unwrap();
    let quoted = clone_in(&home, "it's; rm -rf ~");
    for bad in [outside.canonicalize().unwrap(), link, home.join("not-a-clone"), quoted, home.join("gone"), PathBuf::from("relative")] {
        rig.set(&run, |r| r.spec.clone_path = bad.clone()).await;
        assert!(rig.svc.open_sign_in(&run.id).await.is_err(), "{}", bad.display());
    }
    nothing_opened(&rig);
    let _ = std::fs::remove_dir_all(outside);
}

#[tokio::test]
async fn nothing_opens_when_agents_are_off() {
    let rig = ready().await;
    let run = signed_out(&rig, 1).await;
    let off = RunService::new(rig.fx.core.clone(), Arc::new(crate::runs::toolchain::FixedToolchain(Err(crate::runs::toolchain::ToolchainError::NoEnvironment("agents are off".into())))), Arc::new(|_| {}));
    assert!(off.open_sign_in(&run.id).await.is_err());
}

#[test]
fn iterm_is_opened_the_same_way_with_its_own_name() {
    let file = Path::new("/data/attach/1a2b3c4d.command");
    assert_eq!(open_args(file, TerminalChoice::ITerm), [OsString::from("-a"), "iTerm".into(), file.as_os_str().to_owned()]);
}

fn folder_login() -> crate::runs::provider_env::ProviderEnv {
    login_in(crate::connections::Driver::Claude, "/Users/me/.claude-work")
}

fn login_in(driver: crate::connections::Driver, folder: &str) -> crate::runs::provider_env::ProviderEnv {
    use crate::connections::{ProviderConfig, ProviderInstance};
    use crate::runs::provider_env::{states, ProviderState};
    use crate::runs::provider_folder::Places;
    let instance = ProviderInstance {
        id: "claude_2".into(),
        driver,
        display_name: "Claude personal".into(),
        enabled: true,
        config: ProviderConfig { config_dir: Some(folder.into()), ..Default::default() },
        extra: Default::default(),
    };
    let places = Places { home: Some(Path::new("/Users/me")), data_dir: Path::new("/Users/me/data") };
    match states(&[instance.login()], &places, Some(&crate::runs::env::RunEnv::from_pairs([("PATH", "/bin")]))).remove(0).1 {
        ProviderState::Ready(login) => login,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_script_for_an_instance_with_a_folder_removes_the_other_logins_and_sets_the_folder_before_anything_runs() {
    let dir = tmp("login-lines");
    let (id, claude) = ids();
    let login = folder_login();
    let attach = std::fs::read_to_string(write_attach_file(&dir, Some(&login), &claude, Path::new("/work/ok"), &attach_words(&id)).unwrap()).unwrap();
    let lines: Vec<_> = attach.lines().collect();
    assert_eq!(lines[0], "#!/bin/zsh");
    let unset: Vec<_> = lines[1].strip_prefix("unset ").expect("an unset line").split(' ').collect();
    assert_eq!(unset, crate::connections::Driver::Claude.login_variables()[1..], "every login variable but the folder's");
    assert_eq!(lines[2..], ["export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'", "cd '/work/ok'", "exec '/opt/fake/bin/claude' --resume 1a2b3c4d"]);

    let home = dir.join("home");
    let clone = clone_in(&home, "webshop");
    let sign_in = std::fs::read_to_string(write_sign_in_file(&dir, Some(&login), &claude, &[], &clone, Some(&home)).unwrap()).unwrap();
    assert!(sign_in.starts_with(&format!("#!/bin/zsh\n{}\nexport CLAUDE_CONFIG_DIR='/Users/me/.claude-work'\ncd '", lines[1])), "{sign_in}");
    assert!(sign_in.ends_with("exec '/opt/fake/bin/claude'\n"), "{sign_in}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The rig's toolchain, as the instance `folder_login` describes.
struct AsFolderInstance(Arc<dyn crate::runs::toolchain::ToolchainSource>);

#[async_trait::async_trait]
impl crate::runs::toolchain::ToolchainSource for AsFolderInstance {
    async fn get(&self) -> std::result::Result<Toolchain, crate::runs::toolchain::ToolchainError> {
        let tc = self.0.get().await?;
        let (id, name) = (tc.instance_id.clone(), tc.instance_name.clone());
        Ok(tc.into_instance(&id, &name, Some(folder_login())))
    }

    async fn for_instance(&self, _: &str) -> std::result::Result<Toolchain, crate::runs::toolchain::ToolchainError> {
        self.get().await
    }
}

#[tokio::test]
async fn terminal_opens_as_the_login_of_the_toolchain_the_run_goes_through() {
    let rig = crate::runs::rig::ready_with(|mut svc| {
        svc.tools = Arc::new(AsFolderInstance(svc.tools.clone()));
        svc
    })
    .await;
    let run = signed_out(&rig, 1).await;
    rig.svc.open_sign_in(&run.id).await.unwrap();
    let file = rig.opened.0.lock().unwrap().last().cloned().unwrap();
    let script = std::fs::read_to_string(file).unwrap();
    assert!(script.contains("export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'\ncd '"), "{script}");
}

#[test]
fn the_same_clone_opened_as_two_instances_gets_two_files_so_one_cannot_replace_the_other() {
    let (dir, home) = (tmp("two-logins"), home("two-logins"));
    let clone = clone_in(&home, "webshop");
    let (id, claude) = ids();
    let login = folder_login();
    let plain = write_sign_in_file(&dir, None, &claude, &[], &clone, Some(&home)).unwrap();
    let personal = write_sign_in_file(&dir, Some(&login), &claude, &[], &clone, Some(&home)).unwrap();
    assert_ne!(plain, personal);
    assert!(!std::fs::read_to_string(&plain).unwrap().contains("CLAUDE_CONFIG_DIR"));
    assert!(std::fs::read_to_string(&personal).unwrap().contains("export CLAUDE_CONFIG_DIR="));
    let worktree = Path::new("/work/ok");
    let plain = write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    let personal = write_attach_file(&dir, Some(&login), &claude, worktree, &attach_words(&id)).unwrap();
    assert_ne!(plain, personal, "two logins can name the same session");
    assert!(!std::fs::read_to_string(&plain).unwrap().contains("CLAUDE_CONFIG_DIR"));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn the_sign_in_script_of_an_instance_with_a_folder_removes_the_other_logins_sets_the_folder_and_runs_the_drivers_login() {
    use crate::connections::Driver;
    let dir = tmp("signin-folder");
    let claude = write_provider_signin(&dir, Driver::Claude, Path::new("/opt/fake/bin/claude"), Some(&folder_login())).unwrap();
    let text = std::fs::read_to_string(&claude).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], "#!/bin/zsh");
    assert_eq!(lines[1], format!("unset {}", Driver::Claude.login_variables()[1..].join(" ")));
    assert_eq!(lines[2..], ["export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'", "exec '/opt/fake/bin/claude' auth login"]);

    let codex = write_provider_signin(&dir, Driver::Codex, Path::new("/opt/fake/bin/codex"), Some(&login_in(Driver::Codex, "/Users/me/.codex-work"))).unwrap();
    assert_eq!(
        std::fs::read_to_string(codex).unwrap(),
        "#!/bin/zsh\nunset CODEX_API_KEY OPENAI_API_KEY OPENAI_BASE_URL\nexport CODEX_HOME='/Users/me/.codex-work'\nexec '/opt/fake/bin/codex' login\n"
    );
    let name = claude.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(name.starts_with("provider-signin-") && name.ends_with(".command") && name.len() == "provider-signin-.command".len() + 16, "{name}");
    assert_eq!(std::fs::metadata(&claude).unwrap().permissions().mode() & 0o777, 0o700);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_sign_in_script_of_an_instance_without_a_folder_is_only_the_exec_line() {
    use crate::connections::Driver;
    let dir = tmp("signin-plain");
    for (driver, binary, line) in [(Driver::Claude, "/opt/fake/bin/claude", "exec '/opt/fake/bin/claude' auth login"), (Driver::Codex, "/opt/fake/bin/codex", "exec '/opt/fake/bin/codex' login"), (Driver::Gemini, "/opt/fake/bin/agy", "exec '/opt/fake/bin/agy'")] {
        let file = write_provider_signin(&dir, driver, Path::new(binary), None).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), format!("#!/bin/zsh\n{line}\n"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_sign_in_script_is_refused_for_a_binary_path_that_could_break_out_of_its_quotes() {
    use crate::connections::Driver;
    let dir = tmp("signin-hostile");
    for binary in ["/opt/it's/claude", "/opt/a\nb/claude", "relative/claude"] {
        assert!(write_provider_signin(&dir, Driver::Claude, Path::new(binary), None).is_err(), "{binary:?}");
    }
    assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none(), "no file was written");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn zsh_runs_the_sign_in_script_with_the_folder_set_and_the_shells_keys_gone() {
    use crate::connections::Driver;
    let (dir, home) = (tmp("signin-zsh"), home("signin-zsh"));
    let bin = home.join("fake claude");
    std::fs::write(&bin, "#!/bin/zsh\nprint -rn -- \"$CLAUDE_CONFIG_DIR|${ANTHROPIC_API_KEY-unset}|$*\" > \"$GOSSAMR_OUT\"\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = home.join("out.txt");
    let run = |login: Option<&crate::runs::provider_env::ProviderEnv>| {
        let file = write_provider_signin(&dir, Driver::Claude, &bin, login).unwrap();
        let status = std::process::Command::new("/bin/zsh").arg(&file).env("GOSSAMR_OUT", &out).env("ANTHROPIC_API_KEY", "sk-shell").env("CLAUDE_CONFIG_DIR", "/shell/folder").status().unwrap();
        assert!(status.success());
        std::fs::read_to_string(&out).unwrap()
    };
    assert_eq!(run(Some(&folder_login())), "/Users/me/.claude-work|unset|auth login");
    assert_eq!(run(None), "/shell/folder|sk-shell|auth login", "without a folder Terminal's own environment picks the login");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn opening_a_providers_sign_in_writes_its_script_and_opens_it_in_terminal() {
    use crate::config::AppConfig;
    use crate::runs::env::ShellCapture;
    let dir = tmp("signin-open");
    std::fs::create_dir_all(&dir).unwrap();
    let shell = dir.join("fakeshell");
    std::fs::write(&shell, "#!/bin/sh\nprintf '\\0GOSSAMR_ENV_BEGIN\\0PATH=/usr/bin:/bin\\0'\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let rig = crate::runs::rig::ready_on(crate::inbox::testing::fixture_with_shell(ShellCapture::with_shell(&shell.display().to_string())).await, |s| s).await;
    let claude = rig.fx.home.join(".local/bin/claude");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(&claude, "#!/bin/sh\n[ \"$1\" = \"--version\" ] && { echo '2.1.316 (Claude Code)'; exit 0; }\necho '{\"loggedIn\":false}'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    AppConfig::update(&rig.fx.core.data_dir(), |config| config.providers = vec![crate::connections::default_claude()]).unwrap();

    assert!(rig.svc.open_provider_signin("claude").await.is_err(), "not checked yet");
    rig.fx.core.probe_providers(crate::inbox::Probe::Launch).await;
    rig.svc.open_provider_signin("claude").await.unwrap();
    let file = rig.opened.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), format!("#!/bin/zsh\nexec '{}' auth login\n", claude.display()));
    assert!(rig.svc.open_provider_signin("github").await.is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_word_with_a_quote_or_a_space_is_refused_before_a_script_is_written() {
    let dir = tmp("attach-words");
    let (_, claude) = ids();
    for bad in ["it's", "two words", "$(touch pwned)", "a;b", "a`b`", "line\nbreak", "", "--flag=value", "../x"] {
        for words in [vec!["--resume".to_owned(), bad.to_owned()], vec![bad.to_owned()]] {
            assert!(write_attach_file(&dir, None, &claude, Path::new("/work/ok"), &words).is_err(), "{bad:?}");
        }
    }
    assert!(write_attach_file(&dir, None, &claude, Path::new("/work/ok"), &[]).is_err(), "no words, no session");
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()));
    let (dir2, home) = (tmp("claude-words"), home("claude-words"));
    let clone = clone_in(&home, "webshop");
    assert!(write_sign_in_file(&dir2, None, &claude, &["it's".to_owned()], &clone, Some(&home)).is_err());
    assert!(std::fs::read_dir(&dir2).map_or(true, |mut entries| entries.next().is_none()));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn hand_over_resume_line_is_the_attach_files_command_with_each_word_quoted_on_the_runs_login() {
    let words = ["--resume".to_owned(), "1b2c3d4e-0000-4000-8000-000000000001".to_owned()];
    let line = resume_line(Some(&folder_login()), Path::new("/opt/bin/claude"), Path::new("/work/it's here"), &words).unwrap();
    let (cd, rest) = line.split_once(" && ").unwrap();
    assert_eq!(cd, "cd '/work/it'\\''s here'", "a quote in the path stays one word");
    assert!(rest.ends_with("'/opt/bin/claude' '--resume' '1b2c3d4e-0000-4000-8000-000000000001'"), "{line}");
    assert!(line.contains("CLAUDE_CONFIG_DIR='/Users/me/.claude-work' '/opt/bin/claude'"), "on the run's own login folder: {line}");
    let plain = resume_line(None, Path::new("/opt/bin/claude"), Path::new("/work/w"), &words).unwrap();
    assert_eq!(plain, "cd '/work/w' && '/opt/bin/claude' '--resume' '1b2c3d4e-0000-4000-8000-000000000001'", "the usual login sets nothing");
    assert_eq!(crate::runs::shell::commands(&plain), [vec!["cd", "/work/w"], vec!["/opt/bin/claude", "--resume", "1b2c3d4e-0000-4000-8000-000000000001"]], "a shell reads it as two commands, each word whole");
}
