// SPDX-License-Identifier: Apache-2.0

//! `test.validate` through `avmd` (Phase 3 slice 1). The rules themselves
//! are tested in `avm-test-spec` and `avm-controller`; this checks the
//! method, its params and its result shape.

mod common;

use std::path::PathBuf;

use avm_domain::ClientKind;
use avm_ipc::protocol::codes;
use common::{TestAvmd, rpc_code};
use serde_json::json;

fn example_suite() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/wordcount/suite.yaml")
        .canonicalize()
        .unwrap()
}

#[test]
fn validates_suites_without_qemu() {
    let avmd = TestAvmd::start("sui", None);
    let mut cli = avmd.client(ClientKind::Cli);

    // The example parses and checks; only its templates are missing here.
    let r = cli
        .call("test.validate", json!({"file": example_suite()}))
        .unwrap();
    assert_eq!(r["valid"], false, "{r:#}");
    assert_eq!(r["name"], "wordcount");
    assert!(r["spec_hash"].as_str().unwrap().starts_with("sha256:"));
    assert!(
        r["project_dir"].as_str().unwrap().ends_with("wordcount"),
        "{r:#}"
    );
    let paths: Vec<_> = r["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["targets[0].template", "targets[1].template"]);
    assert_eq!(r["targets"][1]["name"], "windows-11");

    // A broken document is a finding with its location.
    let r = cli
        .call(
            "test.validate",
            json!({"yaml": "schema: 1\nname: t\nsteps: [{run: [x], retry: 1}]\n"}),
        )
        .unwrap();
    assert_eq!(r["valid"], false);
    let msg = r["issues"][0]["message"].as_str().unwrap();
    assert!(
        msg.starts_with("line 3, column ") && msg.contains("retry"),
        "{msg}"
    );

    // An unusable request is an error.
    assert_eq!(
        rpc_code(cli.call("test.validate", json!({"file": "relative.yaml"}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call(
            "test.validate",
            json!({"file": example_suite(), "extra": 1})
        )),
        codes::INVALID_PARAMS
    );
}

#[test]
fn vm_list_takes_all() {
    let avmd = TestAvmd::start("vla", None);
    let mut cli = avmd.client(ClientKind::Cli);
    assert_eq!(cli.call("vm.list", json!(null)).unwrap(), json!([]));
    assert_eq!(
        cli.call("vm.list", json!({"all": true})).unwrap(),
        json!([])
    );
    assert_eq!(
        rpc_code(cli.call("vm.list", json!({"everything": true}))),
        codes::INVALID_PARAMS
    );
}

#[test]
fn test_runs_are_refused_without_templates() {
    let avmd = TestAvmd::start("trn", None);
    let mut cli = avmd.client(ClientKind::Cli);
    let r = cli.call("test.run", json!({"file": example_suite()}));
    assert_eq!(rpc_code(r), codes::INVALID_PARAMS);
    assert_eq!(cli.call("test.runs", json!({})).unwrap(), json!([]));
    assert_eq!(
        rpc_code(cli.call("test.show", json!({"run": "abc"}))),
        codes::NOT_FOUND
    );
    assert_eq!(
        rpc_code(cli.call("test.run", json!({"file": example_suite(), "retry": 1}))),
        codes::INVALID_PARAMS
    );
}

#[test]
fn settings_are_read_and_changed_through_avmd() {
    let avmd = TestAvmd::start("set", None);
    let mut cli = avmd.client(ClientKind::Cli);
    let list = cli.call("settings.list", json!(null)).unwrap();
    let keys: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(keys.len(), 6);
    assert_eq!(list[0]["value"], 2);
    let set = cli
        .call(
            "settings.set",
            json!({"key": "max_concurrent_runs", "value": 1}),
        )
        .unwrap();
    assert_eq!(
        (set["value"].clone(), set["set"].clone()),
        (json!(1), json!(true))
    );
    assert_eq!(
        rpc_code(cli.call("settings.set", json!({"key": "max_vcpus", "value": 0}))),
        codes::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(cli.call("settings.set", json!({"key": "x", "value": 1, "y": 2}))),
        codes::INVALID_PARAMS
    );
    let reset = cli
        .call("settings.reset", json!({"key": "max_concurrent_runs"}))
        .unwrap();
    assert_eq!(
        (reset["value"].clone(), reset["set"].clone()),
        (json!(2), json!(false))
    );
}

#[test]
fn the_suite_schema_and_persistent_runs_through_avmd() {
    let avmd = TestAvmd::start("sch", None);
    let mut cli = avmd.client(ClientKind::Cli);
    let schema = cli.call("test.schema", json!(null)).unwrap();
    assert_eq!(schema["properties"]["schema"]["enum"], json!([1, 2, 3, 4]));
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(
        rpc_code(cli.call("test.schema", json!({"x": 1}))),
        codes::INVALID_PARAMS
    );
    // A run on a VM that does not exist is refused before anything starts.
    assert_eq!(
        rpc_code(cli.call("test.run", json!({"file": example_suite(), "vm": "nope"}))),
        codes::NOT_FOUND
    );
}

#[test]
fn suites_are_parsed_and_rendered_through_avmd() {
    let avmd = TestAvmd::start("spr", None);
    let mut desk = avmd.client(ClientKind::Desktop);

    // The example's model, then back to YAML: the same suite.
    let text = std::fs::read_to_string(example_suite()).unwrap();
    let parsed = desk.call("test.parse", json!({"yaml": text})).unwrap();
    assert_eq!(parsed["issues"], json!([]), "{parsed:#}");
    let suite = parsed["suite"].clone();
    assert_eq!(suite["name"], "wordcount");
    let rendered = desk.call("test.render", json!({"suite": suite})).unwrap();
    assert_eq!(rendered["issues"], json!([]));
    let yaml = rendered["yaml"].as_str().unwrap();
    let again = desk.call("test.parse", json!({"yaml": yaml})).unwrap();
    assert_eq!(again["suite"], parsed["suite"]);

    // Text that does not parse has no model, only the finding.
    let r = desk
        .call("test.parse", json!({"yaml": "schema: 1\nname: [\n"}))
        .unwrap();
    assert!(r.get("suite").is_none(), "{r:#}");
    assert!(
        r["issues"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("line "),
        "{r:#}"
    );

    // A model the form got wrong: findings, with their paths.
    let mut broken = parsed["suite"].clone();
    broken["steps"] = json!([]);
    let r = desk.call("test.render", json!({"suite": broken})).unwrap();
    assert!(r["yaml"].is_string());
    assert_eq!(r["issues"][0]["path"], "steps", "{r:#}");
    let r = desk
        .call("test.render", json!({"suite": {"schema": 1, "name": 3}}))
        .unwrap();
    assert!(r.get("yaml").is_none(), "{r:#}");
    assert_eq!(r["issues"][0]["path"], "");

    // Params are strict.
    assert_eq!(
        rpc_code(desk.call("test.parse", json!({"yaml": "x", "file": "/a"}))),
        codes::INVALID_PARAMS
    );
}
