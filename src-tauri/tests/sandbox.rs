mod support;
use orkestrator::{
    domain::{
        plan::resolve_plan,
        types::{Catalog, TaskConfig},
    },
    execution::sandbox::build_sandbox,
};
use std::{fs, os::unix::fs::symlink};

#[test]
fn protected_subtrees_aliases_and_parent_components_are_denied_before_launch() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let secret = root.path().join("private");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&secret).unwrap();
    symlink(&secret, project.join("alias")).unwrap();
    let mut cat: Catalog = support::fixture("domain/catalog.json");
    cat.projects[0].policy.protected_folders = vec![secret.to_str().unwrap().into()];
    cat.projects[0].policy.allowed_folders = Some(vec![project.to_str().unwrap().into()]);
    let cfg:TaskConfig=serde_json::from_value(serde_json::json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"})).unwrap();
    let plan = resolve_plan(&cat, &cfg).unwrap();
    assert!(build_sandbox(&plan, &project).is_ok());
    assert!(build_sandbox(&plan, &project.join("alias")).is_err());
    assert!(build_sandbox(&plan, &project.join("../project")).is_err());
    let protected = project.join("protected");
    fs::create_dir(&protected).unwrap();
    cat.projects[0]
        .policy
        .protected_folders
        .push(protected.to_str().unwrap().into());
    assert!(build_sandbox(&resolve_plan(&cat, &cfg).unwrap(), &project).is_err());
}

#[cfg(feature = "test-fixtures")]
#[tokio::test]
async fn process_cannot_change_readonly_project_or_reach_host_loopback() {
    use orkestrator::execution::{
        executor::Executor,
        protocol::{ExecutionEvent, SpawnSpec},
        supervisor,
    };
    use serde_json::{Value, json};
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("visible"), b"fixture").unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0));
    let endpoint = listener
        .as_ref()
        .map(|l| l.local_addr().unwrap().to_string())
        .unwrap_or_else(|_| "127.0.0.1:1".to_string());
    let mut cat: Catalog = support::fixture("domain/catalog.json");
    cat.connections[0].network = "offline".into();
    cat.projects[0].policy.external_network = false;
    cat.projects[0].policy.write_files = false;
    cat.projects[0].policy.require_approval = false;
    cat.workflows[0].stages=vec![serde_json::from_value(json!({"id":"test","name":"Test","type":"model","role":null,"successRoute":"finish","errorRoute":"stop"})).unwrap()];
    let cfg: TaskConfig = serde_json::from_value(
        json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"}),
    )
    .unwrap();
    let plan = resolve_plan(&cat, &cfg).unwrap();
    let make = || SpawnSpec {
        executable: env!("CARGO_BIN_EXE_fixture_cli").into(),
        args: vec!["probe-isolation".into(), endpoint.clone()],
        cwd: root.path().into(),
        input: String::new(),
        timeout_ms: 2000,
        sandbox: Some(build_sandbox(&plan, root.path()).unwrap()),
        full_containment: true,
        repository_locks: Vec::new(),
        broker_socket: None,
        tool_baseline: None,
    };
    let exec = Executor {
        supervisor: env!("CARGO_BIN_EXE_orkestrator").into(),
    };
    let spec = make();
    match exec.start(spec).await {
        Err(e) => {
            assert!(
                std::env::var_os("ORKESTRATOR_REQUIRE_ISOLATION").is_none(),
                "required enforcement unavailable: {}",
                e.code
            );
            assert_eq!(e.code, "containment_unavailable");
            assert!(!root.path().join("should-stay-private").exists());
        }
        Ok(mut h) => {
            assert!(listener.is_ok(), "loopback positive control required");
            let Some(ExecutionEvent::Output { text }) = h.next().await else {
                panic!("no child evidence")
            };
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap(),
                json!({"readable":true,"writable":false,"network":false})
            );
            assert_eq!(h.wait().await.unwrap().exit_code, Some(0));
            assert!(!root.path().join("should-stay-private").exists());
        }
    }
    if supervisor::available() {
        let spec = make();
        let original = root.path().join("current");
        let elsewhere = root.path().join("replacement");
        fs::create_dir(&original).unwrap();
        let sandbox = build_sandbox(&plan, &original).unwrap();
        fs::rename(&original, &elsewhere).unwrap();
        fs::create_dir(&original).unwrap();
        let changed = SpawnSpec {
            cwd: original,
            sandbox: Some(sandbox),
            ..spec
        };
        assert!(exec.start(changed).await.is_err());
    }
}

#[test]
fn model_requires_observed_capabilities_for_tool_limits_and_command_execution() {
    use orkestrator::{
        domain::budget::BudgetLedger,
        execution::{adapter::AdapterCapabilities, admission::admit_model},
    };
    let root = tempfile::tempdir().unwrap();
    let mut cat: Catalog = support::fixture("domain/catalog.json");
    let cfg:TaskConfig=serde_json::from_value(serde_json::json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"})).unwrap();
    cat.projects[0].policy.tools = false;
    let plan = resolve_plan(&cat, &cfg).unwrap();
    let cap = AdapterCapabilities {
        fresh_session: true,
        native_delegation_off: true,
        ..Default::default()
    };
    let mut ledger = BudgetLedger::default();
    assert_eq!(
        admit_model(
            &plan,
            &plan.stages[0],
            root.path(),
            &cap,
            None,
            true,
            &mut ledger
        )
        .err()
        .unwrap()
        .code,
        "tool_policy"
    );
    cat.projects[0].policy.commands = false;
    let plan = resolve_plan(&cat, &cfg).unwrap();
    assert!(build_sandbox(&plan, root.path()).is_err());
}
