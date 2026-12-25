// SPDX-License-Identifier: Apache-2.0

//! Text output of `avm`. `--json` bypasses all of this and prints the
//! controller's result unchanged.

use std::io::Write;

use avm_domain::format_size;
use avm_domain::report::utc;
use serde_json::Value;

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("-")
}

fn short(id: &Value) -> String {
    s(id).chars().take(8).collect()
}

fn size(v: &Value) -> String {
    v.as_u64().map(format_size).unwrap_or_else(|| "-".into())
}

fn mib(v: &Value) -> String {
    v.as_u64()
        .map(|m| format_size(m << 20))
        .unwrap_or_else(|| "-".into())
}

pub fn vm_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no VMs");
        return;
    }
    println!(
        "{:<20} {:<9} {:<10} {:>4} {:>9} {:<4} ID",
        "NAME", "STATE", "OS", "CPUS", "MEMORY", "DISK"
    );
    for vm in rows {
        println!(
            "{:<20} {:<9} {:<10} {:>4} {:>9} {:<4} {}",
            s(&vm["name"]),
            s(&vm["state"]),
            s(&vm["guest_os"]),
            vm["vcpus"],
            mib(&vm["memory_mib"]),
            if vm["has_system_disk"] == true {
                "yes"
            } else {
                "no"
            },
            short(&vm["id"])
        );
    }
    let runs = rows.iter().filter(|vm| vm["run_id"].is_string()).count();
    if runs > 0 {
        println!("({runs} of them belong to test runs)");
    }
}

fn issues(title: &str, list: &Value) {
    if let Some(items) = list.as_array().filter(|i| !i.is_empty()) {
        println!("{title}:");
        for i in items {
            println!("  {}: {}", s(&i["field"]), s(&i["message"]));
        }
    }
}

pub fn vm_detail(v: &Value) {
    let c = &v["config"];
    println!("{} ({})", s(&c["name"]), s(&v["id"]));
    match v["pid"].as_u64() {
        Some(pid) => println!("  state     {} (QEMU pid {pid})", s(&v["state"])),
        None => println!("  state     {}", s(&v["state"])),
    }
    println!("  guest os  {}", s(&c["guest_os"]));
    println!("  cpus      {}", c["vcpus"]);
    println!("  memory    {}", mib(&c["memory_mib"]));
    println!("  firmware  {}", s(&c["firmware"]));
    println!("  boot      {}", s(&c["boot"]));
    let network = match s(&c["network"]["mode"]) {
        "nat" => format!("nat ({})", s(&c["network"]["nic"])),
        other => other.to_owned(),
    };
    println!("  network   {network}");
    println!("  display   {}", s(&c["display"]));
    if v["run_id"].is_string() {
        println!("  test run  {}", s(&v["run_id"]));
    }
    if let Some(g) = c["guest"].as_object() {
        let ssh = match v["ssh_port"].as_u64() {
            Some(port) => format!(", ssh on 127.0.0.1:{port}"),
            None => String::new(),
        };
        println!(
            "  guest     {} as {}{ssh}",
            g.get("profile").map(s).unwrap_or("-"),
            g.get("user").map(s).unwrap_or("-")
        );
    }
    guest_detail(v);
    if c["hyperv_enlightenments"] == true {
        println!("  hyper-v   on");
    }
    match c["system_disk"].as_object() {
        Some(d) => {
            let disk = v["disks"]
                .as_array()
                .and_then(|ds| ds.iter().find(|x| x["path"] == d["path"]));
            println!(
                "  disk      {} {} ({})",
                disk.map(|x| short(&x["id"])).unwrap_or_default(),
                disk.map(|x| size(&x["size_bytes"])).unwrap_or_default(),
                s(&d["bus"])
            );
            println!("            {}", s(&d["path"]));
        }
        None => println!("  disk      none"),
    }
    for m in v["media"].as_array().into_iter().flatten() {
        let label = match m["name"].as_str() {
            Some(name) => format!("{name} ({})", short(&m["id"])),
            None => "not in the catalog".to_owned(),
        };
        println!(
            "  cd-rom    {label}{}",
            if m["present"] == false {
                ", FILE MISSING"
            } else {
                ""
            }
        );
        println!("            {}", s(&m["path"]));
    }
    for snap in v["snapshots"].as_array().into_iter().flatten() {
        println!(
            "  snapshot  {} ({} UTC{})",
            s(&snap["name"]),
            snap["created_ms"].as_i64().map(utc).unwrap_or_default(),
            unfinished(snap)
        );
    }
    if let Some(used) = v["screen_used"].as_object() {
        println!(
            "  screen    last used by the agent {} ({} UTC)",
            s(&used["by"]),
            used["at_ms"].as_i64().map(utc).unwrap_or_default()
        );
    }
    issues("warnings", &v["warnings"]);
    issues("cannot start yet", &v["not_ready"]);
    if let Some(e) = v["last_error"].as_object() {
        println!(
            "last error ({} UTC):",
            e["at_ms"].as_i64().map(utc).unwrap_or_default()
        );
        println!("  {}", s(&e["message"]));
        println!("  (more in `avm vm logs {}`)", s(&c["name"]));
    }
}

fn unfinished(snapshot: &Value) -> &'static str {
    if snapshot["state"] == "ready" {
        ""
    } else {
        ", unfinished: delete it"
    }
}

pub fn snapshot_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no snapshots");
        return;
    }
    println!("{:<40} {:<20} {:>9}", "NAME", "TAKEN (UTC)", "DISK");
    for r in rows {
        println!(
            "{:<40} {:<20} {:>9}{}",
            s(&r["name"]),
            r["created_ms"].as_i64().map(utc).unwrap_or_default(),
            size(&r["disk_size_bytes"]),
            unfinished(r)
        );
    }
}

/// The guest section of `vm show`: template, how readiness is checked and
/// the last check of this run.
fn guest_detail(v: &Value) {
    let g = &v["guest"];
    if !g.is_object() {
        return;
    }
    if let Some(t) = g["template"].as_str() {
        println!("  template  {t}");
    }
    let name = s(&v["config"]["name"]);
    let check = s(&g["readiness_check"]);
    let r = &g["readiness"];
    let when = || r["at_ms"].as_i64().map(utc).unwrap_or_default();
    let took = r["took_ms"].as_u64().unwrap_or_default() as f64 / 1000.0;
    if r["ready"] == true {
        println!(
            "  readiness ready ({check}), {took:.1} s, checked {} UTC",
            when()
        );
    } else if r["ready"] == false {
        println!("  readiness NOT READY ({check}), checked {} UTC", when());
        println!("            {}", s(&r["error"]));
        if let Some(h) = r["hint"].as_str() {
            println!("  hint      {h}");
        }
    } else if v["state"] == "running" {
        println!("  readiness not checked in this run ({check}; `avm vm wait-ready {name}`)");
    } else {
        println!("  readiness checked by {check} while the VM runs");
    }
}

/// `vm.logs`: one section per log.
pub fn vm_logs(v: &Value) {
    let mut first = true;
    for log in v["logs"].as_array().into_iter().flatten() {
        if !first {
            println!();
        }
        first = false;
        println!(
            "== {}: {} ({})",
            s(&log["name"]),
            s(&log["description"]),
            s(&log["path"])
        );
        let lines = log["lines"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if log["exists"] == false {
            println!("(not written yet: the VM has not started)");
        } else if lines.is_empty() {
            println!("(empty)");
        } else {
            if log["truncated"] == true {
                println!("…");
            }
            for line in lines {
                println!("{}", s(line));
            }
        }
    }
}

/// One `vm.state_changed` notification.
pub fn vm_event(v: &Value) {
    let mut line = format!(
        "{} {} {} -> {}",
        v["at_ms"].as_i64().map(utc).unwrap_or_default(),
        s(&v["name"]),
        s(&v["previous"]),
        s(&v["state"])
    );
    if let Some(reason) = v["reason"].as_str() {
        line.push_str(&format!(" ({reason})"));
    }
    println!("{line}");
}

/// `vm export`: the file, and what another program has to be told.
pub fn vm_exported(v: &Value) {
    println!(
        "exported VM {} to {} ({}, {})",
        s(&v["vm"]),
        s(&v["path"]),
        s(&v["format"]),
        size(&v["file_bytes"])
    );
    println!(
        "In another program, set up a VM with: {} firmware, the disk on {}, {} vCPUs, {} MiB of \
         memory (guest: {})",
        s(&v["firmware"]),
        s(&v["disk_bus"]),
        v["vcpus"],
        v["memory_mib"],
        s(&v["guest_os"])
    );
}

pub fn vm_deleted(v: &Value) {
    println!("deleted VM {} ({})", s(&v["name"]), s(&v["id"]));
    for d in v["deleted_disks"].as_array().into_iter().flatten() {
        println!("  deleted disk {}", s(d));
    }
    for d in v["detached_disks"].as_array().into_iter().flatten() {
        println!("  kept disk {} (detached)", s(d));
    }
    for f in v["leftover_files"].as_array().into_iter().flatten() {
        println!("  could not remove {}", s(f));
    }
}

pub fn disk_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no disks");
        return;
    }
    println!("{:<12} {:>9} {:<8} PATH", "ID", "SIZE", "VM");
    for d in rows {
        println!(
            "{:<12} {:>9} {:<8} {}",
            s(&d["id"]).chars().take(12).collect::<String>(),
            size(&d["size_bytes"]),
            if d["vm_id"].is_null() {
                "-".to_owned()
            } else {
                short(&d["vm_id"])
            },
            s(&d["path"])
        );
    }
}

pub fn disk(v: &Value) {
    println!("disk {}", s(&v["id"]));
    println!("  size  {} ({})", size(&v["size_bytes"]), s(&v["format"]));
    println!(
        "  vm    {}",
        if v["vm_id"].is_null() {
            "none (detached)".to_owned()
        } else {
            s(&v["vm_id"]).to_owned()
        }
    );
    println!("  path  {}", s(&v["path"]));
}

pub fn disk_deleted(v: &Value) {
    println!("deleted disk {}", s(&v["id"]));
    for f in v["leftover_files"].as_array().into_iter().flatten() {
        println!("  could not remove {}", s(f));
    }
}

pub fn audit(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no audit events");
        return;
    }
    for e in rows {
        let target = e["target"]
            .as_str()
            .map(|t| match t.split_once(':') {
                Some((kind, id)) => format!("{kind}:{}", id.chars().take(8).collect::<String>()),
                None => t.to_owned(),
            })
            .unwrap_or_else(|| "-".into());
        let client = match e["client_detail"].as_str() {
            Some(agent) => format!("{} ({agent})", s(&e["client"])),
            None => s(&e["client"]).to_string(),
        };
        println!(
            "{} UTC  {:<5} {:<6} {:<12} {:<14} {}",
            utc(e["at_ms"].as_i64().unwrap_or(0)),
            client,
            if e["ok"] == true { "ok" } else { "error" },
            s(&e["action"]),
            target,
            e["detail"].as_str().unwrap_or("")
        );
    }
}

pub fn media_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no media");
        return;
    }
    println!(
        "{:<28} {:>9} {:<10} {:<8} USED BY",
        "NAME", "SIZE", "KIND", "ID"
    );
    for m in rows {
        let kind = match (m["managed"] == true, m["present"] == true) {
            (_, false) => "missing",
            (true, true) => "copy",
            (false, true) => "reference",
        };
        let users: Vec<&str> = m["used_by"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        println!(
            "{:<28} {:>9} {:<10} {:<8} {}",
            s(&m["name"]),
            size(&m["size_bytes"]),
            kind,
            short(&m["id"]),
            if users.is_empty() {
                "-".to_owned()
            } else {
                users.join(", ")
            }
        );
    }
}

pub fn media(v: &Value) {
    println!("{} ({})", s(&v["name"]), s(&v["id"]));
    println!(
        "  file     {}{}",
        s(&v["path"]),
        if v["present"] == false {
            " (MISSING)"
        } else {
            ""
        }
    );
    println!(
        "  kind     {}",
        if v["managed"] == true {
            "copy owned by A-VM"
        } else {
            "reference to your file"
        }
    );
    println!("  size     {}", size(&v["size_bytes"]));
    println!("  sha256   {}", s(&v["sha256"]));
    println!(
        "  added    {} UTC",
        v["imported_ms"].as_i64().map(utc).unwrap_or_default()
    );
    let users: Vec<&str> = v["used_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !users.is_empty() {
        println!("  used by  {}", users.join(", "));
    }
}

pub fn media_deleted(v: &Value) {
    println!("removed medium {} ({})", s(&v["name"]), s(&v["id"]));
    if v["file_deleted"] == true {
        println!("  deleted A-VM's copy");
    }
    for f in v["leftover_files"].as_array().into_iter().flatten() {
        println!("  could not remove {}", s(f));
    }
}

pub fn media_check(v: &Value) {
    if v["ok"] == true {
        println!("{}: ok, sha256 {}", s(&v["name"]), s(&v["sha256"]));
    } else {
        println!("{}: {}", s(&v["name"]), s(&v["problem"]));
        println!("  recorded sha256 {}", s(&v["sha256"]));
        if let Some(actual) = v["actual_sha256"].as_str() {
            println!("  current sha256  {actual}");
        }
    }
}

pub fn runtime_list(v: &Value) {
    let rows = v["runtimes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if rows.is_empty() {
        println!("no QEMU runtime found");
    } else {
        println!(
            "  {:<22} {:<9} {:<10} {:<9} DIRECTORY",
            "NAME", "VERSION", "KIND", "STATE"
        );
    }
    for r in rows {
        let marker = if r["active"] == true { "*" } else { " " };
        let state = if r["selected"] == true {
            "selected"
        } else if r["previous"] == true {
            "previous"
        } else {
            "-"
        };
        println!(
            "{marker} {:<22} {:<9} {:<10} {:<9} {}",
            s(&r["name"]),
            r["version"].as_str().unwrap_or("?"),
            if r["managed"] == true {
                "managed"
            } else {
                "unmanaged"
            },
            state,
            s(&r["dir"])
        );
        if let Some(problem) = r["problem"].as_str() {
            println!("    problem: {problem}");
        }
    }
    if !rows.is_empty() {
        println!("(* = used for the next VM start)");
    }
    if let Some(over) = v["override_dir"].as_str() {
        println!("AVM_QEMU_DIR overrides the selection: {over}");
    }
    if let Some(problem) = v["active_problem"].as_str() {
        println!("no usable runtime: {problem}");
    }
}

pub fn runtime_check(v: &Value) {
    let f = &v["facts"];
    if v["ok"] == true {
        print!("{}: ok, QEMU {}", s(&v["dir"]), s(&f["version"]));
        match (f["manifest_id"].as_str(), f["verify_seconds"].as_f64()) {
            (Some(m), Some(secs)) => {
                println!(", managed (manifest {m}, verified in {secs:.2} s)");
            }
            (Some(m), None) => println!(", managed (manifest {m})"),
            _ => println!(", unmanaged (not covered by the runtime manifest)"),
        }
        for note in f["notes"].as_array().into_iter().flatten() {
            println!("  note: {}", s(note));
        }
    } else {
        println!("{}: REFUSED: {}", s(&v["dir"]), s(&v["problem"]));
    }
}

pub fn console(v: &Value) {
    println!("Open this address in a browser on this computer:");
    println!();
    println!("  {}", s(&v["url"]));
    println!();
    println!(
        "It works once, for one viewer, and expires if nobody connects within {} s.",
        v["connect_within_secs"]
    );
    println!("Keep it private: whoever has it can see and use the VM.");
}

pub fn doctor(v: &Value) {
    for c in v["checks"].as_array().into_iter().flatten() {
        let status = match s(&c["status"]) {
            "ok" => "ok",
            "warn" => "WARN",
            "error" => "ERROR",
            "skipped" => "skip",
            other => other,
        };
        println!("{status:<5} {:<17} {}", s(&c["name"]), s(&c["summary"]));
        if let Some(hint) = c["hint"].as_str() {
            println!("      {:<17} hint: {hint}", "");
        }
    }
    if v["ok"] == true {
        println!("A-VM can run VMs on this host.");
    } else {
        println!("A-VM cannot run VMs on this host until the errors are fixed.");
    }
}

pub fn transfer(v: &Value) {
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let mut line = format!(
        "copied {} file(s) in {} director{} ({} bytes) in {:.1} s",
        n("files"),
        n("directories"),
        if n("directories") == 1 { "y" } else { "ies" },
        n("bytes"),
        v["seconds"].as_f64().unwrap_or(0.0)
    );
    if n("excluded") > 0 {
        line.push_str(&format!("; {} excluded", n("excluded")));
    }
    println!("{line}");
    if n("skipped") > 0 {
        let named: Vec<&str> = v["skipped_paths"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        println!(
            "skipped {} symlink(s) or special file(s): {}{}",
            n("skipped"),
            named.join(", "),
            if n("skipped") > named.len() as u64 {
                ", …"
            } else {
                ""
            }
        );
    }
}

pub fn guest_ready(v: &Value) {
    let agent = match v["agent_seconds"].as_f64() {
        Some(a) => format!(", guest agent after {a:.1} s"),
        None => String::new(),
    };
    let ssh = match v["ssh_port"].as_u64() {
        Some(port) => format!("; ssh on 127.0.0.1:{port}"),
        // A VM from an ISO template has no SSH access.
        None => String::new(),
    };
    println!(
        "guest of {} is ready after {:.1} s{agent}{ssh}",
        s(&v["name"]),
        v["seconds"].as_f64().unwrap_or(0.0),
    );
}

pub fn password_set(v: &Value) {
    println!(
        "password of {} set in VM {}; log in at its console as {}",
        s(&v["user"]),
        s(&v["vm_name"]),
        s(&v["user"])
    );
}

pub fn screenshot(v: &Value) {
    let still = match v["still"].as_bool() {
        Some(false) => ", taken while it was still changing",
        _ => "",
    };
    println!(
        "screen of VM {}: {} ({}x{}{still})",
        s(&v["vm_name"]),
        s(&v["file"]),
        v["width"],
        v["height"]
    );
}

pub fn excerpt(v: &Value) {
    let places = match v["places"].as_u64() {
        Some(1) => "in one place of the picture".to_owned(),
        Some(n) => format!("in {n} places of the picture: a click needs a larger one"),
        None => "A-VM could not count in time in how many places the picture shows it".to_owned(),
    };
    println!(
        "excerpt {} ({}x{}), {places}",
        s(&v["file"]),
        v["width"],
        v["height"]
    );
}

pub fn input_done(v: &Value) {
    let n = v["actions"].as_u64().unwrap_or(0);
    println!(
        "{n} action{} done in VM {}",
        if n == 1 { "" } else { "s" },
        s(&v["vm_name"])
    );
}

pub fn logged_in(v: &Value) {
    let already = if v["opened"] == false { " already" } else { "" };
    println!(
        "the desktop of {} in VM {} is open{already}",
        s(&v["user"]),
        s(&v["vm_name"])
    );
}

pub fn opened(v: &Value) {
    let vm = s(&v["vm_name"]);
    if v["asks"] == true {
        println!(
            "not started yet: Windows asks something on the screen of VM {vm} first; look with \
             `avm vm screenshot` or `avm console`"
        );
        return;
    }
    match v["pid"].as_u64() {
        Some(pid) => println!("started on the desktop of VM {vm} (process {pid})"),
        None => println!("started on the desktop of VM {vm}"),
    }
}

pub fn template_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no templates");
        return;
    }
    println!(
        "{:<24} {:<9} {:<8} {:<5} {:>9} {:<8} VMS",
        "NAME", "STATE", "OS", "KIND", "SIZE", "ID"
    );
    for t in rows {
        let vms = t["vms"].as_array().map(Vec::len).unwrap_or(0);
        println!(
            "{:<24} {:<9} {:<8} {:<5} {:>9} {:<8} {vms}",
            s(&t["name"]),
            s(&t["state"]),
            s(&t["guest_os"]),
            template_kind(&t["kind"]),
            size(&t["size_bytes"]),
            short(&t["id"]),
        );
    }
}

/// `disk` or `iso`, for the KIND column.
fn template_kind(kind: &Value) -> &'static str {
    match kind.as_str() {
        Some("live_iso") => "iso",
        _ => "disk",
    }
}

/// How a template's guest got the QEMU Guest Agent, for people.
fn guest_agent(agent: &str, guest_os: &str) -> String {
    match agent {
        "pinned" => "QEMU Guest Agent from the pinned package".into(),
        "package_manager" => "QEMU Guest Agent from the guest's package manager".into(),
        "none" if guest_os == "linux" => {
            "none: built without network access and without the pinned package; \
             readiness over SSH only"
                .into()
        }
        "none" => "none (readiness over SSH)".into(),
        other => other.to_owned(),
    }
}

pub fn template(v: &Value) {
    println!("{} ({})", s(&v["name"]), s(&v["id"]));
    match v["progress"].as_str() {
        Some(p) => println!("  state     {} ({p})", s(&v["state"])),
        None => println!("  state     {}", s(&v["state"])),
    }
    println!("  guest os  {}", s(&v["guest_os"]));
    println!("  firmware  {}", s(&v["firmware"]));
    let live = v["kind"].as_str() == Some("live_iso");
    if !live {
        println!("  user      {}", s(&v["guest_user"]));
    }
    println!("  source    {}", s(&v["source"]));
    if live {
        match v["login_user"].as_str() {
            Some(user) => {
                println!("  kind      live ISO, booted as it is");
                println!("  login     {user} (from the ISO), on the serial console");
            }
            None => println!("  kind      live ISO, booted as it is; no login"),
        }
        if let Some(sha) = v["iso_sha256"].as_str() {
            println!("  iso       sha-256 {sha}");
        }
        let menu = if v["boot_menu_enter"].as_bool() == Some(false) {
            "left alone"
        } else {
            "Enter at a still boot menu"
        };
        println!("  boot menu {menu}");
        match (v["login_user"].as_str(), v["ready_text"].as_str()) {
            (Some(_), _) => println!("  ready if  the login prompt shows on the serial console"),
            (None, Some(t)) => println!("  ready if  {t:?} appears on the serial port"),
            (None, None) => println!("  ready if  the screen stands still for 10 s"),
        }
    }
    if let Some(agent) = v["guest_agent"].as_str() {
        println!("  agent     {}", guest_agent(agent, s(&v["guest_os"])));
    }
    println!(
        "  disk      {} {}",
        size(&v["size_bytes"]),
        s(&v["disk_path"])
    );
    if let Some(sha) = v["disk_sha512"].as_str() {
        println!("  sha-512   {sha}");
    }
    if let Some(ms) = v["created_ms"].as_i64() {
        println!("  created   {} UTC", utc(ms));
    }
    if let Some(ms) = v["ready_ms"].as_i64() {
        println!("  ready     {} UTC", utc(ms));
    }
    let vms: Vec<&str> = v["vms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !vms.is_empty() {
        println!("  vms       {}", vms.join(", "));
    }
    if let Some(sha) = v["setup_sha256"].as_str() {
        println!("  setup     sha-256 {sha}");
    }
    let children: Vec<&str> = v["children"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !children.is_empty() {
        println!("  base of   {}", children.join(", "));
    }
    if let Some(e) = v["error"].as_str() {
        println!("  error     {}", e.replace('\n', "\n            "));
    }
}

/// `test.validate`: the targets as resolved, then every finding.
pub fn suite_check(v: &Value) {
    let name = v["name"].as_str().unwrap_or("(unreadable)");
    if v["valid"] == true {
        println!("suite {name} is valid");
    } else {
        println!("suite {name} is not valid");
    }
    if let Some(h) = v["spec_hash"].as_str() {
        println!("  spec hash {h}");
    }
    if let Some(d) = v["project_dir"].as_str() {
        println!("  project   {d}");
    }
    for t in v["targets"].as_array().into_iter().flatten() {
        let family = t["family"].as_str().unwrap_or("unusable");
        println!(
            "  target    {} (template {}, {family})",
            s(&t["name"]),
            s(&t["template"])
        );
    }
    for h in v["helpers"].as_array().into_iter().flatten() {
        println!(
            "  helper    {} (template {}, {})",
            s(&h["name"]),
            s(&h["template"]),
            h["family"].as_str().unwrap_or("unusable")
        );
    }
    for i in v["issues"].as_array().into_iter().flatten() {
        match i["path"].as_str() {
            Some(p) if !p.is_empty() => println!("  error     {p}: {}", s(&i["message"])),
            _ => println!("  error     {}", s(&i["message"])),
        }
    }
    for n in v["notes"].as_array().into_iter().flatten() {
        println!("  note      {}: {}", s(&n["path"]), s(&n["message"]));
    }
}

/// One `test.event` notification of a followed run. Step output goes to
/// `out` and `err` unchanged; everything else is a line on `out`.
pub fn run_event(v: &Value, out: &mut dyn Write, err: &mut dyn Write) -> std::io::Result<()> {
    let target = |v: &Value| format!("[{}]", v["name"].as_str().unwrap_or("?"));
    match v["event"].as_str() {
        Some("target") => {
            let line = match v["error"].as_str() {
                Some(e) => format!("{} {}: {e}", target(v), s(&v["state"])),
                None => format!("{} {}", target(v), s(&v["state"])),
            };
            writeln!(out, "==> {line}")?;
        }
        Some("waiting") => {
            writeln!(out, "==> {} {}", target(v), s(&v["reason"]))?;
        }
        Some("step_started") => {
            writeln!(out, "==> step {} ({})", step_title(v), s(&v["phase"]))?;
        }
        Some("output") => {
            let data = v["base64"]
                .as_str()
                .and_then(avm_guest::encoding::base64_decode)
                .unwrap_or_default();
            if v["stream"] == "stderr" {
                err.write_all(&data)?;
                err.flush()?;
            } else {
                out.write_all(&data)?;
            }
        }
        Some("step_finished") => {
            let seconds = v["seconds"].as_f64().unwrap_or_default();
            let mut line = format!("==> step {}: {}", s(&v["name"]), s(&v["result"]));
            if v["result"] != "skipped" {
                line.push_str(&format!(" ({seconds:.1} s)"));
            }
            if let Some(m) = v["message"].as_str() {
                line.push_str(&format!(", {m}"));
            }
            writeln!(out, "{line}")?;
        }
        _ => {}
    }
    out.flush()
}

pub fn run_list(v: &Value) {
    let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        println!("no test runs");
        return;
    }
    println!(
        "{:<10} {:<9} {:<24} {:<7} TARGETS",
        "ID", "STATE", "SUITE", "CLIENT"
    );
    for r in rows {
        let targets: Vec<String> = r["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| format!("{} {}", s(&t["name"]), s(&t["state"])))
            .collect();
        println!(
            "{:<10} {:<9} {:<24} {:<7} {}",
            short(&r["id"]),
            s(&r["state"]),
            s(&r["suite_name"]),
            s(&r["client"]),
            targets.join(", ")
        );
    }
}

fn setting_value(v: &Value, bytes: bool) -> String {
    match v.as_u64() {
        Some(n) if bytes => format_size(n),
        Some(n) => n.to_string(),
        None => v.to_string(),
    }
}

pub fn settings(v: &Value) {
    println!(
        "{:<20} {:>10} {:>10}  DESCRIPTION",
        "SETTING", "VALUE", "DEFAULT"
    );
    for st in v.as_array().into_iter().flatten() {
        let bytes = st["bytes"] == true;
        let mark = if st["set"] == true { "*" } else { " " };
        println!(
            "{:<20} {:>10}{mark}{:>10}  {}",
            s(&st["key"]),
            setting_value(&st["value"], bytes),
            setting_value(&st["default"], bytes),
            s(&st["description"])
        );
    }
    println!("(* set by you; the others take their default)");
}

pub fn storage_usage(v: &Value) {
    println!(
        "{:<9} {:<8} {:<24} {:>10}  NOTE",
        "KIND", "ID", "NAME", "SIZE"
    );
    for it in v["items"].as_array().into_iter().flatten() {
        let mut note = Vec::new();
        if let Some(state) = it["state"].as_str() {
            note.push(state.to_owned());
        }
        if let Some(vm) = it["vm_id"].as_str() {
            note.push(format!("attached to vm:{}", short(&Value::from(vm))));
        }
        if let Some(run) = it["run_id"].as_str() {
            note.push(format!("run:{}", short(&Value::from(run))));
        }
        if it["in_data_dir"] != true {
            note.push("outside the data directory".into());
        }
        println!(
            "{:<9} {:<8} {:<24} {:>10}  {}",
            s(&it["kind"]),
            short(&it["id"]),
            s(&it["name"]),
            size(&it["bytes"]),
            note.join(", ")
        );
    }
    println!();
    println!("data directory {}", s(&v["data_dir"]));
    println!(
        "items {}, other files {}, free {}",
        size(&v["items_bytes"]),
        size(&v["other_bytes"]),
        size(&v["free_bytes"])
    );
}

pub fn setting(v: &Value) {
    let bytes = v["bytes"] == true;
    let how = if v["set"] == true { "" } else { " (default)" };
    println!(
        "{} = {}{how}",
        s(&v["key"]),
        setting_value(&v["value"], bytes)
    );
}

/// What the user should know before an agent is let in.
pub const AGENTS_SEE_SCREENS: &str = "agents can see the screen of every running VM and use its \
     mouse and keyboard; the pictures go to the agent's provider";

pub fn mcp_status(v: &Value) {
    mcp_enabled(v);
    if v["enabled"] == true {
        println!("{AGENTS_SEE_SCREENS}");
    }
}

pub fn mcp_enabled(v: &Value) {
    if v["enabled"] == true {
        println!("MCP: enabled; agents may use A-VM through avm-mcp");
    } else {
        println!("MCP: disabled; agents are refused (enable with `avm mcp enable`)");
    }
    mcp_paths(v);
}

pub fn mcp_paths(v: &Value) {
    let dirs = v["allowed_dirs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if dirs.is_empty() {
        println!(
            "agents may use their project directory only (add more with `avm mcp allow <dir>`)"
        );
    } else {
        println!("agents may use their project directory and:");
        for d in dirs {
            println!("  {}", s(d));
        }
    }
}

pub fn run_deleted(v: &Value) {
    println!(
        "deleted test run {} ({})",
        short(&v["id"]),
        s(&v["suite_name"])
    );
    if let Some(left) = v["leftover"].as_str() {
        println!("  warning: {left}");
    }
}

pub fn run_cancelled(v: &Value) {
    println!(
        "cancelling run {} ({})",
        short(&v["id"]),
        s(&v["suite_name"])
    );
}

/// `test history`: the runs, then a letter per run for each step.
pub fn run_history(v: &Value) {
    let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
    println!("the last runs of {}, newest first", s(&v["suite_name"]));
    for r in list("runs") {
        println!(
            "  {}  {} UTC  {}",
            short(&r["id"]),
            utc(r["created_ms"].as_i64().unwrap_or(0)),
            s(&r["state"])
        );
    }
    println!("steps in the same order (P pass, F fail, E error, - did not run)");
    for step in list("steps") {
        let results: String = step["results"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| match r.as_str() {
                Some("pass") => 'P',
                Some("fail") => 'F',
                Some("error") => 'E',
                _ => '-',
            })
            .collect();
        println!(
            "  {results}  {} [{}] {}",
            s(&step["target"]),
            s(&step["phase"]),
            s(&step["name"])
        );
        let flaky = &step["flaky"];
        if let (Some(passed), Some(not)) = (flaky["passed"].as_u64(), flaky["not_passed"].as_u64())
        {
            println!(
                "    flaky: passed {passed} of {} runs on the same files and the same template",
                passed + not
            );
        }
    }
}

/// `test report`: the report itself, as A-VM wrote it.
pub fn run_report(v: &Value) {
    print!("{}", s(&v["text"]));
}

/// A step's name, and the helper it ran on.
fn step_title(v: &Value) -> String {
    match v["on"].as_str() {
        Some(on) => format!("{} (on {on})", s(&v["name"])),
        None => s(&v["name"]).to_owned(),
    }
}

pub fn run_detail(v: &Value) {
    println!(
        "run {} ({}): {}",
        short(&v["id"]),
        s(&v["suite_name"]),
        s(&v["state"])
    );
    if let Some(e) = v["error"].as_str() {
        println!("  error     {e}");
    }
    println!("  id        {}", s(&v["id"]));
    println!("  spec hash {}", s(&v["spec_hash"]));
    println!("  files     {}", s(&v["dir"]));
    if let Some(r) = v["report"].as_str() {
        println!("  report    {r}");
    }
    if let Some(j) = v["junit"].as_str() {
        println!("  junit     {j}");
    }
    if let Some(h) = v["html"].as_str() {
        println!("  html      {h}");
    }
    for t in v["targets"].as_array().into_iter().flatten() {
        let mut line = format!(
            "  target    {} ({}): {}",
            s(&t["name"]),
            s(&t["template"]),
            s(&t["state"])
        );
        let helpers = || t["helpers"].as_array().into_iter().flatten();
        if t["vm_preserved"] == true {
            line.push_str(&format!(", VM {} kept", s(&t["vm_name"])));
        }
        println!("{line}");
        for h in helpers() {
            let mut line = format!("    helper    {} ({})", s(&h["name"]), s(&h["template"]));
            if t["vm_preserved"] == true
                && let Some(vm) = h["vm_name"].as_str()
            {
                line.push_str(&format!(", VM {vm} kept"));
            }
            println!("{line}");
        }
        if let Some(e) = t["error"].as_str() {
            println!("    {e}");
        }
        for st in t["steps"].as_array().into_iter().flatten() {
            let mut line = format!("    {:<9} {}", s(&st["result"]), step_title(st));
            if let Some(m) = st["message"].as_str() {
                line.push_str(&format!(": {m}"));
            }
            println!("{line}");
        }
    }
}

pub fn template_deleted(v: &Value) {
    println!("deleted template {} ({})", s(&v["name"]), short(&v["id"]));
    for f in v["leftover_files"].as_array().into_iter().flatten() {
        println!("  could not remove {}", s(f));
    }
}
