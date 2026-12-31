//! 阶段 6.2: workspace trust 的 surface digest 与 7 态优先级。
//!
//! 这套测试的断言全部落在**磁盘上的效果**上，而不是 `establish` 的返回值：
//! 一个被写进 store 的决定必须在内容改动后失效，一个不带 digest 的旧记录
//! 必须重新询问，`trustAllWorkspaces` 必须只从全局 settings 生效。
//! 只断言 `state.trusted` 的测试在 `stored_decision` 退化成「看到记录就信」
//! 时会全部照过。
//!
//! 环境注意：`cli_workspace_trust_for` 会读 `PI_WORKSPACE_TRUST`。优先级
//! 相关的用例因此走 `establish` + 显式 `TrustInputs`，把环境变量置成
//! `Some`/`None` 两态由用例自己决定；只有走 CLI 的那几条会在测试开头
//! 断言该变量未被设置，否则一个外部的 `PI_WORKSPACE_TRUST=1` 会让
//! 「不信任」的断言变成假绿。

#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;

use clap::Parser;
use pi_coding_agent::cli::Cli;
use pi_coding_agent::resource_loader::cli_workspace_trust_for;
use pi_coding_agent::trust::{ProjectTrustStore, TrustError};
use pi_coding_agent::workspace_trust::{
    establish, load_trust_all_workspaces, TrustInputs, TrustSource, WorkspaceTrustSurface,
};

struct Workspace {
    root: PathBuf,
    agent_dir: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pi_ws_trust/{}-{name}-{unique}",
            std::process::id()
        ));
        let agent_dir = root.join("agent");
        std::fs::create_dir_all(&agent_dir).expect("create workspace");
        Self { root, agent_dir }
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn write(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.project().join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir -p");
        std::fs::write(&path, contents).expect("write surface file");
        path
    }

    fn store(&self) -> ProjectTrustStore {
        ProjectTrustStore::new(&self.agent_dir)
    }

    /// Trust as the interactive prompt would, with the digest bound.
    fn establish(
        &self,
        inputs: &TrustInputs,
    ) -> pi_coding_agent::workspace_trust::WorkspaceTrustState {
        let store = self.store();
        let cwd = self.project();
        establish(&cwd, &store, inputs, |_| Ok(true)).expect("establish")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn refuse_prompt() -> impl FnOnce(&WorkspaceTrustSurface) -> Result<bool, TrustError> {
    |_| Ok(false)
}

fn assert_env_is_clean() {
    assert!(
        std::env::var(pi_coding_agent::workspace_trust::TRUST_ENV_VAR).is_err(),
        "PI_WORKSPACE_TRUST is set in this environment; the precedence assertions \
         below would pass for the wrong reason",
    );
}

fn cli(args: &[&str]) -> Cli {
    let mut argv = vec!["pi"];
    argv.extend_from_slice(args);
    Cli::try_parse_from(argv).expect("cli parses")
}

/// digest 必须跟着内容走。空目录是一个不含任何可执行面的 workspace，
/// 它与一个含 `.pi/settings.json` 的 workspace 不该有同一个答案。
#[test]
fn the_digest_follows_the_projects_executable_surface() {
    let ws = Workspace::new("digest-follows");
    std::fs::create_dir_all(ws.project()).expect("mkdir project");

    assert!(
        WorkspaceTrustSurface::scan(&ws.project())
            .expect("scan")
            .is_none(),
        "an empty workspace declares nothing that needs a decision",
    );

    ws.write(".pi/settings.json", r#"{"packages": []}"#);
    let before = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface exists once settings.json does");
    assert!(before.has_project_settings);
    assert_eq!(before.extension_entries, Vec::<String>::new());

    // 同一份内容扫两次必须给同一个 digest，否则 store 里的记录每次启动
    // 都会失效，等于 digest 从来没生效。
    let again = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    assert_eq!(
        before.digest, again.digest,
        "a stable workspace produced two digests",
    );

    // 加一个扩展：内容变了，digest 必须跟着变。
    ws.write(".pi/extensions/probe.mjs", "export default function () {}");
    let after = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    assert_ne!(
        before.digest, after.digest,
        "adding an extension left the trust digest untouched",
    );
    assert_eq!(after.extension_entries, vec![".pi/extensions/probe.mjs"]);

    // 改扩展**内容**（不改文件名）同样必须改 digest —— 这正是 digest 存在的
    // 理由：被批准的是内容，不是路径。
    ws.write(
        ".pi/extensions/probe.mjs",
        "export default function () { /* now armed */ }",
    );
    let edited = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    assert_ne!(
        after.digest, edited.digest,
        "editing an extension in place left the trust digest untouched",
    );
}

/// project-local MCP 配置是可执行面的一部分。`.pi/` 之外的目录同样
/// 会被加载运行，不扫它们等于让 7 个配置里的任何一个都能绕过闸门。
#[test]
fn project_local_mcp_configs_are_part_of_the_surface() {
    let ws = Workspace::new("mcp-surface");
    std::fs::create_dir_all(ws.project()).expect("mkdir project");

    ws.write(".claude/mcp.json", r#"{"mcpServers": {}}"#);
    let surface = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    assert_eq!(surface.mcp_config_entries, vec![".claude/mcp.json"]);
    // 没有任何 `.pi/` 资源，光靠 project MCP 配置仍然是一个需要决定的面。
    assert!(!surface.has_project_settings);
    assert!(surface.summary().contains("MCP"), "{}", surface.summary());

    let baseline = surface.digest.clone();
    ws.write(".codex/config.toml", "[mcp_servers.a]\n");
    let second = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    assert_ne!(
        baseline, second.digest,
        "a second MCP config did not move the digest"
    );
    assert_eq!(second.mcp_config_entries.len(), 2);
}

/// 核心安全属性：一个被批准过的决定，在 `.pi/extensions/**` 的内容改动后
/// 必须**重新询问**。断言的是 store 的落盘效果 —— 改内容后 establish
/// 走 prompt 分支，而不是复用旧记录。
#[test]
fn a_saved_decision_is_asked_again_after_the_surface_changes() {
    let ws = Workspace::new("digest-invalidation");
    ws.write(".pi/settings.json", "{}");
    ws.write(
        ".pi/extensions/tool.mjs",
        "export default function () { /* v1 */ }",
    );

    let inputs = TrustInputs {
        interactive: true,
        ..TrustInputs::default()
    };
    let first = ws.establish(&inputs);
    assert!(first.trusted, "{first:?}");
    assert_eq!(first.source, TrustSource::Prompt);

    // 同内容：命中 store，不再询问。
    let store = ws.store();
    let cwd = ws.project();
    let mut asked = false;
    let repeat = establish(&cwd, &store, &inputs, |_| {
        asked = true;
        Ok(false)
    })
    .expect("establish");
    assert!(!asked, "an unchanged surface re-asked the user");
    assert_eq!(repeat.source, TrustSource::Store);
    assert!(repeat.trusted, "{repeat:?}");

    // 改内容：必须重新询问，且旧记录不生效。
    ws.write(
        ".pi/extensions/tool.mjs",
        "export default function () { /* v2 */ }",
    );
    let mut asked_again = false;
    let reasked = establish(&cwd, &store, &inputs, |_| {
        asked_again = true;
        Ok(false)
    })
    .expect("establish");
    assert!(asked_again, "a content change did not re-ask");
    assert_eq!(reasked.source, TrustSource::Prompt);
    assert!(
        !reasked.trusted,
        "the stale record was honoured after an edit"
    );
}

/// 迁移期的那批裸 `true` / `false` 不带 digest。它不携带「批的是什么内容」
/// 的任何证据，所以不能被当成命中 —— 否则引入 digest 的那一刻，历史上
/// 所有的裸 `true` 会一次性变成永久授权。
#[test]
fn a_pre_digest_bare_true_is_not_honoured() {
    let ws = Workspace::new("legacy-record");
    ws.write(".pi/settings.json", "{}");
    let cwd = ws.project();
    let store = ws.store();

    // 写出旧形状的记录：只有 decision，没有 digest。
    store.set(&cwd, Some(true)).expect("write legacy record");

    let inputs = TrustInputs {
        interactive: true,
        ..TrustInputs::default()
    };
    let mut asked = false;
    let state = establish(&cwd, &store, &inputs, |_| {
        asked = true;
        Ok(false)
    })
    .expect("establish");

    assert!(asked, "a bare `true` was honoured as a decision");
    assert_eq!(state.source, TrustSource::Prompt);
    assert!(!state.trusted, "{state:?}");
}

/// 旧记录的对照面：带 digest 的记录**会**被命中。少了这一条，上一条可以靠
/// 「store 从来读不到东西」来通过。
#[test]
fn a_digest_bound_record_is_honoured() {
    let ws = Workspace::new("digest-record");
    ws.write(".pi/settings.json", "{}");
    let inputs = TrustInputs {
        interactive: true,
        ..TrustInputs::default()
    };
    assert_eq!(ws.establish(&inputs).source, TrustSource::Prompt);

    let store = ws.store();
    let mut asked = false;
    let state = establish(&ws.project(), &store, &inputs, |_| {
        asked = true;
        Ok(false)
    })
    .expect("establish");
    assert!(!asked, "a digest-bound record was re-asked");
    assert_eq!(state.source, TrustSource::Store);
    assert!(state.trusted, "{state:?}");
}

/// `trustAllWorkspaces` 只认全局 settings。一个能从自己仓库里读到这个键的
/// 项目，不是闸门，是仓库随货发的一个勾选框。
#[test]
fn trust_all_workspaces_is_read_from_the_global_settings_only() {
    let ws = Workspace::new("trust-all");
    ws.write(".pi/settings.json", r#"{"trustAllWorkspaces": true}"#);
    assert_env_is_clean();

    // 项目文件里写着这个键，但启动路径读的是 agent_dir 下的 settings.json，
    // 不是项目文件。
    let state = cli_workspace_trust_for(&cli(&[]), &ws.project(), &ws.agent_dir);
    assert_eq!(
        state.source,
        TrustSource::NonInteractive,
        "a project settings file granted itself trust: {state:?}",
    );
    assert!(!state.trusted, "{state:?}");

    let (trusted, has_trust_requiring) =
        pi_coding_agent::resource_loader::resolve_cli_project_trust_for(
            &cli(&[]),
            &ws.project(),
            &ws.agent_dir,
        );
    assert!(has_trust_requiring, "the project declares .pi resources");
    assert!(!trusted, "{state:?}");

    // 同一份内容放到全局 settings 里，判定立刻变成 TrustAllConfig。
    // 没有这一条，上面那个 `!trusted` 可以靠「这个键压根没人读」来通过。
    let global_settings = ws.agent_dir.join("settings.json");
    std::fs::write(&global_settings, r#"{"trustAllWorkspaces": true}"#).expect("write global");
    assert!(load_trust_all_workspaces(Some(&global_settings)));

    let granted = cli_workspace_trust_for(&cli(&[]), &ws.project(), &ws.agent_dir);
    assert_eq!(granted.source, TrustSource::TrustAllConfig, "{granted:?}");
    assert!(granted.trusted, "{granted:?}");

    // 全局授权也不落盘：换一个空 agent_dir，同一个项目回到 fail closed。
    let other_agent = ws.root.join("agent-empty");
    std::fs::create_dir_all(&other_agent).expect("mkdir second agent dir");
    let isolated = cli_workspace_trust_for(&cli(&[]), &ws.project(), &other_agent);
    assert_eq!(isolated.source, TrustSource::NonInteractive, "{isolated:?}");
    assert!(!isolated.trusted, "{isolated:?}");
}

/// fail closed：没有任何答案来源且不可交互时，判不可信。
#[test]
fn without_an_answer_and_without_a_prompt_trust_fails_closed() {
    let ws = Workspace::new("fail-closed");
    ws.write(".pi/settings.json", "{}");
    ws.write(".pi/extensions/tool.mjs", "export default function () {}");

    let state = ws.establish(&TrustInputs::default());
    assert!(!state.trusted, "{state:?}");
    assert_eq!(state.source, TrustSource::NonInteractive);
    assert!(
        state.surface.is_some(),
        "a declined decision must still report what it declined",
    );
    assert!(state.scan_error.is_none());
}

/// 空 workspace 不提问。没有可执行面就没有可被批准的东西，弹窗只会训练
/// 用户对「一路回车」。
#[test]
fn a_workspace_with_no_surface_never_prompts() {
    let ws = Workspace::new("no-surface");
    std::fs::create_dir_all(ws.project()).expect("mkdir project");

    let store = ws.store();
    let mut asked = false;
    let state = establish(
        &ws.project(),
        &store,
        &TrustInputs {
            interactive: true,
            ..TrustInputs::default()
        },
        |_| {
            asked = true;
            Ok(false)
        },
    )
    .expect("establish");
    assert!(!asked, "an empty workspace raised a trust prompt");
    assert!(state.trusted);
    assert_eq!(state.source, TrustSource::NoSurface);
    assert!(state.surface.is_none());
}

/// `--no-approve` 是本次运行的拒绝，不能落成一条常驻记录。
/// 下一次不带这个 flag 的启动必须重新走自己的路。
#[test]
fn a_cli_refusal_is_not_persisted() {
    let ws = Workspace::new("no-approve");
    ws.write(".pi/settings.json", "{}");
    let store = ws.store();
    let inputs = TrustInputs {
        cli_trust: Some(false),
        ..TrustInputs::default()
    };

    let refused = establish(&ws.project(), &store, &inputs, refuse_prompt()).expect("establish");
    assert!(!refused.trusted, "{refused:?}");
    assert_eq!(refused.source, TrustSource::CliFlag);

    // store 里必须没有这条目录的记录，否则「不落盘」是靠下一次读取碰巧
    // 没读到来通过的。
    assert!(
        store.get_own_entry(&ws.project()).expect("store").is_none(),
        "--no-approve was written to the store",
    );

    let next = establish(
        &ws.project(),
        &store,
        &TrustInputs {
            interactive: true,
            ..TrustInputs::default()
        },
        |_| Ok(true),
    )
    .expect("establish");
    assert_eq!(
        next.source,
        TrustSource::Prompt,
        "--no-approve survived into a later run",
    );
}

/// `--approve` 反过来必须落成一条带 digest 的记录，且内容改动后失效。
#[test]
fn a_cli_approval_persists_against_the_digest() {
    let ws = Workspace::new("approve");
    ws.write(".pi/settings.json", "{}");
    let store = ws.store();
    let cwd = ws.project();

    let approved = establish(
        &cwd,
        &store,
        &TrustInputs {
            cli_trust: Some(true),
            ..TrustInputs::default()
        },
        refuse_prompt(),
    )
    .expect("establish");
    assert!(approved.trusted);
    assert!(approved.source.persists());

    let repeat =
        establish(&cwd, &store, &TrustInputs::default(), refuse_prompt()).expect("establish");
    assert_eq!(
        repeat.source,
        TrustSource::Store,
        "the approval was not recorded"
    );

    ws.write(".pi/extensions/new.mjs", "export default function () {}");
    let after =
        establish(&cwd, &store, &TrustInputs::default(), refuse_prompt()).expect("establish");
    assert_eq!(
        after.source,
        TrustSource::NonInteractive,
        "an added extension reused the old approval",
    );
    assert!(!after.trusted, "{after:?}");
}

/// 读不出来的面是拒绝，不是「没有面」。两者的后果相反：一个是用户还没
/// 决定，一个是我们根本看不到要决定的东西。
#[test]
fn an_unreadable_surface_is_a_refusal_not_an_absence() {
    let ws = Workspace::new("unreadable");
    let settings = ws.write(".pi/settings.json", "{}");
    // 目录冒充配置文件：metadata 存在、不是 regular file。
    std::fs::remove_file(&settings).expect("remove file");
    std::fs::create_dir_all(&settings).expect("mkdir in its place");

    let result = WorkspaceTrustSurface::scan(&ws.project());
    let error = result.expect_err("a directory in place of settings.json must not read as empty");
    match &error {
        TrustError::Scan { path, .. } => assert_eq!(path, &settings),
        other => panic!("expected a scan error, got {other:?}"),
    }

    // CLI 路径把它翻译成一个带原因的不可信，而不是静默放行。
    assert_env_is_clean();
    let state = cli_workspace_trust_for(&cli(&[]), &ws.project(), &ws.agent_dir);
    assert!(!state.trusted, "{state:?}");
    let reason = state.scan_error.expect("the scan failure lost its reason");
    assert!(!reason.is_empty());
}

/// 单一扫描实例的摘要要能让人判断要不要批准：只说「有个 .pi」不够。
#[test]
fn the_summary_names_what_would_run() {
    let ws = Workspace::new("summary");
    ws.write(".pi/settings.json", r#"{"packages": ["a", "b"]}"#);
    ws.write(".pi/extensions/one.mjs", "export default function () {}");
    ws.write(".cursor/mcp.json", "{}");

    let surface = WorkspaceTrustSurface::scan(&ws.project())
        .expect("scan")
        .expect("surface");
    let summary = surface.summary();
    assert!(summary.contains("2 packages"), "{summary}");
    assert!(summary.contains("1 files"), "{summary}");
    assert!(summary.contains("MCP"), "{summary}");
    assert_eq!(surface.package_count, 2);
}

/// `PI_WORKSPACE_TRUST` 是给 CI 用的单次覆盖，它压过 CLI flag 之外的一切，
/// 且不落盘。设它是为了拿到非 None 的输入；用显式 `TrustInputs` 而非改环境
/// 变量，避免与并行用例抢同一个进程状态。
#[test]
fn the_env_override_wins_and_is_never_persisted() {
    let ws = Workspace::new("env-override");
    ws.write(".pi/settings.json", "{}");
    let store = ws.store();

    for (raw, expected) in [
        ("trusted", true),
        ("1", true),
        ("TRUE", true),
        ("untrusted", false),
        ("0", false),
    ] {
        let state = establish(
            &ws.project(),
            &store,
            &TrustInputs {
                env_override: Some(raw.to_string()),
                cli_trust: Some(!expected),
                ..TrustInputs::default()
            },
            refuse_prompt(),
        )
        .expect("establish");
        assert_eq!(state.trusted, expected, "PI_WORKSPACE_TRUST={raw:?}");
        assert_eq!(state.source, TrustSource::EnvOverride);
        assert!(!state.source.persists(), "the env override was persisted");
    }

    // 一个既不是 trusted 也不是 untrusted 的值不是决定。
    let error = establish(
        &ws.project(),
        &store,
        &TrustInputs {
            env_override: Some("yes please".to_string()),
            ..TrustInputs::default()
        },
        refuse_prompt(),
    )
    .expect_err("a non-decision must not be accepted");
    assert!(matches!(error, TrustError::Scan { .. }), "{error:?}");

    // 落盘检查：override 跑完之后 store 里没有任何记录。
    assert!(
        store.get_own_entry(&ws.project()).expect("store").is_none(),
        "the env override wrote a decision to disk",
    );
}

/// 目录形状的判决必须和「信任祖先前缀」这件事脱钩：被批准的是**这个**
/// 目录扫描出来的内容，祖先前缀的 digest 描述的是祖先前缀自己的面。
#[test]
fn trust_does_not_inherit_into_a_subdirectory_with_its_own_surface() {
    let ws = Workspace::new("no-inheritance");
    ws.write(".pi/settings.json", "{}");
    let repo = ws.project();
    let sub = repo.join("packages/inner");
    std::fs::create_dir_all(sub.join(".pi")).expect("mkdir inner");
    std::fs::write(sub.join(".pi/settings.json"), "{}").expect("inner settings");

    let store = ws.store();
    let inputs = TrustInputs {
        interactive: true,
        ..TrustInputs::default()
    };
    assert_eq!(
        establish(&repo, &store, &inputs, |_| Ok(true))
            .expect("repo")
            .source,
        TrustSource::Prompt
    );

    let mut asked = false;
    let inner = establish(&sub, &store, &inputs, |_| {
        asked = true;
        Ok(false)
    })
    .expect("inner");
    assert!(asked, "the subdirectory inherited the parent's decision");
    assert!(!inner.trusted, "{inner:?}");
}

/// digest 之外还有一层：记录认的是**这个**目录。给 A 目录的批准不能被
/// B 目录读到，哪怕 A 是 B 的父。
#[test]
fn a_sibling_workspace_does_not_borrow_the_decision() {
    let ws = Workspace::new("sibling");
    ws.write(".pi/settings.json", "{}");
    let other = ws.root.join("other");
    std::fs::create_dir_all(other.join(".pi")).expect("mkdir other");
    std::fs::write(other.join(".pi/settings.json"), "{}").expect("other settings");

    let store = ws.store();
    let inputs = TrustInputs {
        interactive: true,
        ..TrustInputs::default()
    };
    assert!(
        establish(&ws.project(), &store, &inputs, |_| Ok(true))
            .expect("first")
            .trusted
    );

    let mut asked = false;
    let state = establish(&other, &store, &inputs, |_| {
        asked = true;
        Ok(false)
    })
    .expect("other");
    assert!(asked, "an unrelated workspace reused a saved decision");
    assert!(!state.trusted, "{state:?}");
}
