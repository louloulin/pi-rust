//! Port of `test/harness-registry.test.ts`.

mod harness_support;

use std::sync::Arc;

use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::agent::{agent_hooks, resolve_agent, resolve_settings};
use pi_durable::harness::task::define_task;
use pi_durable::harness::NextTaskState;
use pi_durable::harness::{generation_hook, tool_hook};
use pi_durable::harness::{
    section, wrap_section, wrap_tool, Agent, AgentState, Extension, HarnessSettings, HookHandlers,
    HookRegistration, ModelRef, NameSelection, PartialProgressPolicy, PromptInput, Registry,
    RegistrySnapshot, Settings, Task, ToolRegistration,
};
use pi_durable::ids::ConversationId;
use serde_json::json;

fn tool(name: &str) -> ToolRegistration {
    text_tool(name, "")
}

fn task(name: &str, version: u32) -> Task {
    define_task(
        name,
        version,
        |_| Ok(json!({"phase": "run"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("run", |_task, _runtime, _context| async move { Ok(()) })
    .build()
}

fn names(extensions: &[Arc<Extension>]) -> Vec<String> {
    extensions.iter().map(|e| e.name.clone()).collect()
}

fn tool_names(tools: &[ToolRegistration]) -> Vec<String> {
    tools.iter().map(|t| t.name.clone()).collect()
}

fn list(items: &[&str]) -> NameSelection {
    NameSelection::List(items.iter().map(|s| s.to_string()).collect())
}

fn edit(add: &[&str], remove: &[&str]) -> NameSelection {
    let to = |items: &[&str]| {
        if items.is_empty() {
            None
        } else {
            Some(items.iter().map(|s| s.to_string()).collect())
        }
    };
    NameSelection::Edit {
        add: to(add),
        remove: to(remove),
    }
}

fn resolve(
    state: Option<&AgentState>,
    snapshot: &RegistrySnapshot,
    settings: HarnessSettings,
    reports: &Mutex<Vec<String>>,
) -> Agent {
    let settings: Settings = resolve_settings(&settings);
    resolve_agent(state, snapshot, &settings, &|error| {
        reports.lock().push(error)
    })
}

fn resolve_plain(state: Option<&AgentState>, snapshot: &RegistrySnapshot) -> Agent {
    resolve(
        state,
        snapshot,
        HarnessSettings::default(),
        &Mutex::new(Vec::new()),
    )
}

#[test]
fn installs_replaces_in_place_and_uninstalls_extensions_by_name() {
    let registry = Registry::new();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let seen = seen.clone();
        let registry = registry.clone();
        let _unsubscribe = registry.clone().subscribe(move || {
            seen.lock()
                .push(names(registry.snapshot().installed()).join(","))
        });
    }
    let a = Arc::new(Extension::new("a").with_tool(tool("read")));
    let b = Arc::new(
        Extension::new("b")
            .with_tool(tool("read"))
            .with_tool(tool("bash")),
    );
    registry.install(a.clone()).unwrap();
    registry.install(b.clone()).unwrap();
    let before = registry.snapshot();
    let a2 = Arc::new(Extension::new("a").with_tool(tool("grep")));
    registry.install(a2.clone()).unwrap();
    let now = registry.snapshot();
    assert_eq!(names(now.installed()), ["a", "b"]);
    assert!(Arc::ptr_eq(&now.extension("a").unwrap(), &a2));
    let tools: Vec<String> = now
        .tools()
        .iter()
        .map(|(e, t)| format!("{}@{}", t.name, e.name))
        .collect();
    assert_eq!(tools, ["grep@a", "read@b", "bash@b"]);
    // Old snapshots stay as they were.
    assert!(Arc::ptr_eq(&before.extension("a").unwrap(), &a));
    assert_eq!(before.tools()[0].1.name, "read");
    // Uninstall matches the name; a later install appends.
    registry.uninstall("a").unwrap();
    registry.uninstall("a").unwrap();
    assert_eq!(names(registry.snapshot().installed()), ["b"]);
    registry.install(a).unwrap();
    assert_eq!(names(registry.snapshot().installed()), ["b", "a"]);
    assert_eq!(*seen.lock(), ["a", "a,b", "a,b", "b", "b,a"]);
}

#[test]
fn validates_the_registry_as_it_would_be_after_an_install_and_publishes_nothing_when_invalid() {
    let registry = Registry::new();
    registry
        .install(Extension::new("tasks").with_task(task("app.index", 1)))
        .unwrap();
    let published = Arc::new(Mutex::new(0));
    {
        let published = published.clone();
        let _unsubscribe = registry.subscribe(move || *published.lock() += 1);
    }
    let before = registry.snapshot();
    let noop = |_: PromptInput, _| async { Ok(Some(String::new())) };
    let invalid: Vec<(Extension, &str)> = vec![
        (
            Extension::new("x")
                .with_tool(tool("read"))
                .with_tool(tool("read")),
            "two tools named read",
        ),
        (
            Extension::new("x")
                .with_section(section("a", noop))
                .with_section(section("a", noop)),
            "two sections",
        ),
        (
            Extension::new("x").with_section(section("Bad Key", noop)),
            "must match",
        ),
        (
            Extension::new("x").with_section(section("instructions", noop)),
            "reserved",
        ),
        (
            Extension::new("x").with_task(task("pi.generation", 1)),
            "already installed",
        ),
        (
            Extension::new("x").with_task(task("app.index", 1)),
            "already installed",
        ),
    ];
    for (extension, message) in invalid {
        let error = registry.install(extension).unwrap_err().to_string();
        assert!(error.contains(message), "{error} should contain {message}");
    }
    assert!(registry.snapshot().same(&before));
    assert_eq!(*published.lock(), 0);
    // Replacing the extension that holds a task name is valid.
    registry
        .install(Extension::new("tasks").with_task(task("app.index", 2)))
        .unwrap();
    assert_eq!(
        registry
            .snapshot()
            .task("app.index")
            .unwrap()
            .definition
            .version,
        2
    );
}

#[test]
fn always_holds_the_built_in_tasks_which_are_not_an_extension() {
    let registry = Registry::new();
    let task_names = |snapshot: RegistrySnapshot| {
        snapshot
            .tasks()
            .iter()
            .map(|t| t.definition.name.clone())
            .collect::<Vec<_>>()
    };
    assert!(registry.snapshot().installed().is_empty());
    assert_eq!(
        task_names(registry.snapshot()),
        ["pi.generation", "pi.tool", "pi.compaction"]
    );
    registry
        .install(Extension::new("custom").with_task(task("app.custom", 1)))
        .unwrap();
    assert_eq!(
        task_names(registry.snapshot()),
        ["pi.generation", "pi.tool", "pi.compaction", "app.custom"]
    );
    assert!(registry.snapshot().task("app.custom").is_some());
    registry.uninstall("custom").unwrap();
    assert!(registry.snapshot().task("app.custom").is_none());
}

#[test]
fn keeps_the_default_of_a_progress_interval_given_as_none() {
    let settings = HarnessSettings {
        progress: PartialProgressPolicy {
            partial_interval_ms: None,
            output_interval_ms: Some(250),
        },
        ..Default::default()
    };
    let progress = resolve_settings(&settings).progress;
    assert_eq!(
        (progress.partial_interval_ms, progress.output_interval_ms),
        (100, 250)
    );
}

fn coding() -> Arc<Extension> {
    let mut preamble = section("preamble", |_, _| async {
        Ok(Some("You code.".to_owned()))
    });
    preamble.tag = Some(false);
    Arc::new(
        Extension::new("coding")
            .with_tool(tool("read"))
            .with_tool(tool("bash"))
            .with_tool(tool("edit"))
            .with_section(preamble)
            .with_section(section("cwd", |_, _| async {
                Ok(Some("/repo".to_owned()))
            })),
    )
}

fn skills() -> Arc<Extension> {
    Arc::new(
        Extension::new("skills")
            .with_section(section("skills", |_, _| async { Ok(Some("S".to_owned())) })),
    )
}

fn reviewer() -> Arc<Extension> {
    Arc::new(
        Extension::new("reviewer").with_section(section("role", |_, _| async {
            Ok(Some("Review.".to_owned()))
        })),
    )
}

#[test]
fn selects_the_default_an_array_or_the_default_edited_by_add_and_remove() {
    let registry = Registry::new();
    let (coding, skills) = (coding(), skills());
    for extension in [coding.clone(), skills.clone(), reviewer()] {
        registry.install(extension).unwrap();
    }
    let snapshot = registry.snapshot();
    assert_eq!(
        names(&resolve_plain(None, &snapshot).extensions),
        ["coding", "skills", "reviewer"]
    );
    let with_default = || HarnessSettings {
        extensions: Some(vec![coding.clone(), skills.clone()]),
        ..Default::default()
    };
    let reports = Mutex::new(Vec::new());
    let state = AgentState::default();
    assert_eq!(
        names(&resolve(Some(&state), &snapshot, with_default(), &reports).extensions),
        ["coding", "skills"]
    );
    let state = AgentState {
        extensions: Some(list(&["reviewer", "coding"])),
        ..Default::default()
    };
    assert_eq!(
        names(&resolve(Some(&state), &snapshot, with_default(), &reports).extensions),
        ["reviewer", "coding"]
    );
    // Add appends, remove drops, duplicates keep their first position, uninstalled names are skipped.
    let state = AgentState {
        extensions: Some(edit(&["reviewer", "coding", "gone"], &["skills"])),
        ..Default::default()
    };
    assert_eq!(
        names(&resolve(Some(&state), &snapshot, with_default(), &reports).extensions),
        ["coding", "reviewer"]
    );
    // An old object stands for its name: the installed extension is selected.
    let stale = HarnessSettings {
        extensions: Some(vec![Arc::new(Extension::new("skills")), skills.clone()]),
        ..Default::default()
    };
    let resolved = resolve(Some(&AgentState::default()), &snapshot, stale, &reports).extensions;
    assert_eq!(resolved.len(), 1);
    assert!(Arc::ptr_eq(&resolved[0], &skills));
}

#[test]
fn skips_uninstalled_names_and_resolves_them_again_once_they_are_installed() {
    let local = Registry::new();
    local.install(coding()).unwrap();
    let state = AgentState {
        extensions: Some(list(&["coding", "skills"])),
        ..Default::default()
    };
    assert_eq!(
        names(&resolve_plain(Some(&state), &local.snapshot()).extensions),
        ["coding"]
    );
    local.install(skills()).unwrap();
    assert_eq!(
        names(&resolve_plain(Some(&state), &local.snapshot()).extensions),
        ["coding", "skills"]
    );
}

#[test]
fn replaces_same_name_tools_in_place_wraps_the_winner_then_applies_the_filter() {
    let local = Registry::new();
    let mut venv_bash = tool("bash");
    venv_bash.description = "venv bash".into();
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let timing = {
        let calls = calls.clone();
        Extension::new("timing")
            .with_wrap(wrap_tool("bash", |inner| {
                Ok(ToolRegistration {
                    description: format!("{} (timed)", inner.description),
                    ..inner.clone()
                })
            }))
            .with_wrap(wrap_tool("bash", |inner| {
                Ok(ToolRegistration {
                    description: format!("{} [2]", inner.description),
                    ..inner.clone()
                })
            }))
            .with_wrap(wrap_tool("grep", move |_| {
                calls.lock().push("grep".into());
                Ok(tool("grep"))
            }))
    };
    for extension in [
        coding(),
        Arc::new(Extension::new("venv").with_tool(venv_bash)),
        Arc::new(timing),
    ] {
        local.install(extension).unwrap();
    }
    let reports = Mutex::new(Vec::new());
    let agent = resolve(
        None,
        &local.snapshot(),
        HarnessSettings::default(),
        &reports,
    );
    let described: Vec<(String, String)> = agent
        .tools
        .iter()
        .map(|t| (t.name.clone(), t.description.clone()))
        .collect();
    assert_eq!(
        described,
        [
            ("read".to_owned(), "read tool".to_owned()),
            ("bash".to_owned(), "venv bash (timed) [2]".to_owned()),
            ("edit".to_owned(), "edit tool".to_owned()),
        ]
    );
    assert!(reports.lock().is_empty());
    assert!(calls.lock().is_empty());

    let state = AgentState {
        tools: Some(list(&["edit", "missing", "read", "edit"])),
        ..Default::default()
    };
    assert_eq!(
        tool_names(&resolve_plain(Some(&state), &local.snapshot()).tools),
        ["edit", "read"]
    );
    let state = AgentState {
        tools: Some(edit(&[], &["bash"])),
        ..Default::default()
    };
    assert_eq!(
        tool_names(&resolve_plain(Some(&state), &local.snapshot()).tools),
        ["read", "edit"]
    );
}

#[test]
fn drops_a_tool_or_section_whose_wrapper_fails_or_renames_it_and_reports_the_failure() {
    let local = Registry::new();
    let broken = Extension::new("broken")
        .with_wrap(wrap_tool("read", |_| Err("wrapper failed".to_owned())))
        .with_wrap(wrap_tool("edit", |inner| {
            Ok(ToolRegistration {
                name: "renamed".into(),
                ..inner.clone()
            })
        }))
        .with_wrap(wrap_section("cwd", |_| {
            Err("section wrapper failed".to_owned())
        }));
    local.install(coding()).unwrap();
    local.install(broken).unwrap();
    let reports = Mutex::new(Vec::new());
    let agent = resolve(
        None,
        &local.snapshot(),
        HarnessSettings::default(),
        &reports,
    );
    assert_eq!(tool_names(&agent.tools), ["bash"]);
    assert_eq!(
        agent
            .sections
            .iter()
            .map(|s| s.key.clone())
            .collect::<Vec<_>>(),
        ["preamble"]
    );
    assert_eq!(
        *reports.lock(),
        [
            "wrapper failed",
            "Wrapper renamed edit to renamed",
            "section wrapper failed"
        ]
    );
}

#[tokio::test]
async fn orders_sections_by_extension_replaces_same_keys_in_place_and_renders_instructions_last_and_unwrapped(
) {
    let local = Registry::new();
    let mut preamble = section("preamble", |_, _| async {
        Ok(Some("You review.".to_owned()))
    });
    preamble.tag = Some(false);
    let override_ = Extension::new("override")
        .with_section(preamble)
        .with_wrap(wrap_section("cwd", |inner| {
            let inner = inner.clone();
            let render = inner.render.clone();
            Ok(pi_durable::harness::PromptSection {
                render: Arc::new(move |input, context| {
                    let render = render.clone();
                    Box::pin(async move {
                        Ok(render(input, context).await?.map(|text| format!("{text}!")))
                    })
                }),
                ..inner
            })
        }))
        .with_wrap(wrap_section("instructions", |_| Err("never".to_owned())));
    for extension in [coding(), skills(), Arc::new(override_)] {
        local.install(extension).unwrap();
    }
    let reports = Mutex::new(Vec::new());
    let state = AgentState {
        instructions: Some("Be terse.".into()),
        ..Default::default()
    };
    let agent = resolve(
        Some(&state),
        &local.snapshot(),
        HarnessSettings::default(),
        &reports,
    );

    let setup = setup();
    let harness = open(memory(), &setup).await;
    let mut rendered = Vec::new();
    for item in &agent.sections {
        let input = PromptInput {
            conversation_id: ConversationId(1),
            agent: agent.clone(),
            env: None,
            shown: Default::default(),
            read: harness.session().clone(),
        };
        rendered.push((
            item.key.clone(),
            (item.render)(input, ctx().clone()).await.unwrap(),
        ));
    }
    let expected = [
        ("preamble", "You review."),
        ("cwd", "/repo!"),
        ("skills", "S"),
        ("instructions", "Be terse."),
    ];
    assert_eq!(
        rendered,
        expected.map(|(k, v)| (k.to_owned(), Some(v.to_owned())))
    );
    assert_eq!(agent.sections.last().unwrap().tag, None);
    assert!(reports.lock().is_empty());
}

fn handlers_id(handlers: &HookHandlers) -> *const () {
    match handlers {
        HookHandlers::Tool(h) => Arc::as_ptr(h) as *const (),
        HookHandlers::Generation(h) => Arc::as_ptr(h) as *const (),
        HookHandlers::Compaction(h) => Arc::as_ptr(h) as *const (),
        HookHandlers::Custom(h) => Arc::as_ptr(h) as *const (),
    }
}

struct Marker(#[allow(dead_code)] u8);
impl pi_durable::harness::ToolHooks for Marker {}
impl pi_durable::harness::GenerationHooks for Marker {}

#[test]
fn collects_hooks_of_the_selected_extensions_in_extension_order_and_applies_field_defaults() {
    let local = Registry::new();
    let first: HookRegistration = tool_hook(Marker(1));
    let second: HookRegistration = tool_hook(Marker(2));
    let (id1, id2) = (handlers_id(&first.handlers), handlers_id(&second.handlers));
    local
        .install(
            Extension::new("a")
                .with_hook(first)
                .with_hook(generation_hook(Marker(3))),
        )
        .unwrap();
    local
        .install(Extension::new("b").with_hook(second))
        .unwrap();
    let ids = |agent: &Agent, task: &str| {
        agent_hooks(agent, task)
            .iter()
            .map(handlers_id)
            .collect::<Vec<_>>()
    };
    let snapshot = local.snapshot();
    assert_eq!(ids(&resolve_plain(None, &snapshot), "pi.tool"), [id1, id2]);
    let state = AgentState {
        extensions: Some(list(&["b", "a"])),
        ..Default::default()
    };
    assert_eq!(
        ids(&resolve_plain(Some(&state), &snapshot), "pi.tool"),
        [id2, id1]
    );
    let state = AgentState {
        extensions: Some(list(&["b"])),
        ..Default::default()
    };
    assert!(ids(&resolve_plain(Some(&state), &snapshot), "pi.generation").is_empty());

    let defaults = resolve_plain(None, &snapshot);
    assert!(defaults.model.is_none());
    assert_eq!(defaults.thinking_level, "off");
    assert!(defaults.cwd.is_none());
    let state = AgentState {
        model: Some(ModelRef::new("p", "m")),
        thinking_level: Some("high".into()),
        cwd: Some("/w".into()),
        ..Default::default()
    };
    let agent = resolve_plain(Some(&state), &snapshot);
    assert_eq!(agent.model, Some(ModelRef::new("p", "m")));
    assert_eq!(
        (agent.thinking_level.as_str(), agent.cwd.as_deref()),
        ("high", Some("/w"))
    );
}
