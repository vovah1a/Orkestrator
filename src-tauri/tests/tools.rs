mod support;
use orkestrator::{
    domain::{
        plan::resolve_plan,
        types::{Catalog, TaskConfig},
    },
    execution::{executor::Executor, tools::*},
    storage::objects::ObjectStore,
};
use serde_json::json;

#[tokio::test]
async fn run_check_uses_verified_argv_and_policy_without_model_sessions() {
    let mut c: Catalog = support::fixture("domain/catalog.json");
    c.workflows[0].stages = vec![
        serde_json::from_value(json!({"id":"verify","name":"Check","type":"tool",
        "tool":"run_check","successRoute":"finish","errorRoute":"stop","access":{"command":true}}))
        .unwrap(),
    ];
    c.projects[0].policy.require_approval = false;
    let t: TaskConfig = serde_json::from_value(
        json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"}),
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let workdir = root.path().join("project");
    std::fs::create_dir(&workdir).unwrap();
    let source = workdir.join("example.txt");
    std::fs::write(&source, "before").unwrap();
    let objects = ObjectStore::open(&root.path().join("objects")).unwrap();
    let bytes = serde_json::to_vec(
        &json!({"argv":["/usr/bin/printf","%s","$HOME literal"],"cwd":workdir,"timeout":5}),
    )
    .unwrap();
    let object = objects.put(&mut &bytes[..]).unwrap();
    let plan = resolve_plan(&c, &t).unwrap();
    let baseline = orkestrator::execution::sandbox::build_sandbox(&plan, &workdir)
        .unwrap()
        .code_state(&workdir)
        .unwrap();
    let input = ToolInput::from_artifact(&objects, &object, &baseline, &workdir, "verify").unwrap();
    assert!(plan.stages[0].connections.is_empty());
    assert!(ToolRegistry.prepare("unknown", &input, &plan).is_err());
    let spec = ToolRegistry.prepare("run_check", &input, &plan).unwrap();
    let run = Executor {
        supervisor: env!("CARGO_BIN_EXE_orkestrator").into(),
    }
    .start_admitted(spec)
    .await;
    match run {
        Err(e) => {
            assert!(
                std::env::var_os("ORKESTRATOR_REQUIRE_ISOLATION").is_none(),
                "required isolation: {}",
                e.code
            );
            assert_eq!(e.code, "containment_unavailable");
        }
        Ok(h) => {
            let r = h.wait().await.unwrap();
            assert_eq!(r.exit_code, Some(0));
            assert_eq!(r.transcript.result, Some(true));
            assert_eq!(r.transcript.stdout_bytes, 13);
            assert_eq!(r.transcript.baseline.as_ref(), Some(&baseline));
        }
    }
    let prepared = ToolRegistry.prepare("run_check", &input, &plan).unwrap();
    std::fs::write(&source, "after!").unwrap();
    let stale = Executor {
        supervisor: env!("CARGO_BIN_EXE_orkestrator").into(),
    }
    .start_admitted(prepared)
    .await;
    assert_eq!(
        stale
            .err()
            .expect("changed code must be refused before spawn")
            .code,
        "code_changed"
    );
    c.projects[0].policy.commands = false;
    assert!(
        ToolRegistry
            .prepare("run_check", &input, &resolve_plan(&c, &t).unwrap())
            .is_err()
    );
}
