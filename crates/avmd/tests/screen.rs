// SPDX-License-Identifier: Apache-2.0

//! `vm.screen` and `vm.input` with a real QEMU (ADR-0043). A boot sector
//! that shows and reports each key is the guest, so nothing is downloaded.
//! Mouse and desktop are in `windows_guest.rs`. Needs `AVM_TEST_QEMU_DIR`:
//!
//! ```text
//! AVM_TEST_QEMU_DIR=<qemu dir> cargo test -p avmd --test screen -- --ignored --nocapture
//! ```

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use avm_domain::ClientKind;
use avm_guest::encoding::base64_decode;
use avm_ipc::protocol::codes;
use common::{BOOT_ISO_MESSAGE, Beside, TestAvmd, rpc_code, typing_iso, wait_for_serial};
use serde_json::{Value, json};

/// The pixels of a picture, and its width.
fn pixels(png: &[u8]) -> (Vec<[u8; 3]>, usize) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut data).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    (data.as_chunks::<3>().0.to_vec(), info.width as usize)
}

/// The first `letters` characters that `after` has and `before` has not, as
/// a picture, and where they are. The guest writes 9 x 16 pixels each.
fn cut_new_text(before: &[u8], after: &[u8], letters: usize) -> (Vec<u8>, usize, usize) {
    let ((old, width), (new, _)) = (pixels(before), pixels(after));
    let changed: Vec<usize> = (0..new.len()).filter(|&i| old[i] != new[i]).collect();
    let left = changed.iter().map(|i| i % width).min().unwrap() / 9 * 9;
    let top = changed[0] / width / 16 * 16;
    let data: Vec<u8> = (top..top + 16)
        .flat_map(|y| &new[y * width + left..][..9 * letters])
        .flatten()
        .copied()
        .collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 9 * letters as u32, 16);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&data).unwrap();
    writer.finish().unwrap();
    (out, left, top)
}

fn png(screen: &Value) -> Vec<u8> {
    let png = base64_decode(screen["png_base64"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    png
}

#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn typed_text_arrives_and_the_screen_shows_it() {
    let qemu = PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR"));
    let avmd = TestAvmd::start("scr", Some(&qemu));
    let iso = avmd.data_dir().join("..").join("typing.iso");
    std::fs::write(&iso, typing_iso()).unwrap();
    let mut cli = avmd.client(ClientKind::Cli);
    cli.call("media.add", json!({"path": iso, "name": "typing"}))
        .unwrap();
    let vm = cli
        .call(
            "vm.create",
            json!({"name": "t", "firmware": "bios", "memory_mib": 128,
                   "disk_size_bytes": 64 << 20, "cdrom": "typing"}),
        )
        .unwrap();
    let id = vm["id"].as_str().unwrap().to_owned();
    cli.call("vm.start", json!({"vm": "t"})).unwrap();
    wait_for_serial(&avmd, &id, BOOT_ISO_MESSAGE, Duration::from_secs(60));

    let started = Instant::now();
    let empty = cli.call("vm.screen", json!({"vm": "t"})).unwrap();
    eprintln!(
        "screen {{\"seconds\": {:.2}, \"size\": \"{}x{}\"}}",
        started.elapsed().as_secs_f64(),
        empty["width"],
        empty["height"]
    );
    // The cursor of the text mode blinks, and still it stands still.
    assert_eq!(
        empty["still"], true,
        "{}x{}",
        empty["width"], empty["height"]
    );

    // Everything a US keyboard has, long enough for many batches.
    let line: String = (' '..='~').chain(['\t', '\n']).collect();
    let text = line.repeat(2);
    let started = Instant::now();
    let done = cli
        .call_with_timeout(
            "vm.input",
            json!({"vm": "t", "actions": [{"type": text}, {"keys": ["ctrl-a", "shift-a"]}]}),
            Duration::from_secs(120),
        )
        .unwrap();
    let seconds = started.elapsed().as_secs_f64();
    eprintln!(
        "typed {{\"characters\": {}, \"seconds\": {seconds:.1}}}",
        text.len()
    );
    assert_eq!(done["screen"]["still"], true);
    assert_ne!(png(&done["screen"]), png(&empty));
    let serial = avmd.data_dir().join("vms").join(&id).join("serial.log");
    let log = std::fs::read(serial).unwrap();
    let start = log
        .windows(BOOT_ISO_MESSAGE.len())
        .position(|w| w == BOOT_ISO_MESSAGE.as_bytes())
        .unwrap();
    let arrived = &log[start + BOOT_ISO_MESSAGE.len() + 2..];
    let expected = text.replace('\n', "\r") + "\u{1}A";
    assert_eq!(
        String::from_utf8_lossy(arrived),
        expected,
        "what the guest read"
    );

    // An agent that types loses the VM as soon as the user disables MCP.
    cli.call("mcp.enable", Value::Null).unwrap();
    let mut agent = avmd.client(ClientKind::Mcp);
    let typing = std::thread::spawn(move || {
        let actions = json!([{"wait": 40_000}, {"type": "too late"}]);
        agent.call_with_timeout(
            "vm.input",
            json!({"vm": "t", "actions": actions}),
            Duration::from_secs(60),
        )
    });
    std::thread::sleep(Duration::from_secs(1));
    cli.call("mcp.disable", Value::Null).unwrap();
    let started = Instant::now();
    let refused = typing.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(rpc_code(refused), codes::NOT_ALLOWED);

    // Nothing is left behind, and a VM that is off says so.
    let pictures = |dir: PathBuf| {
        std::fs::read_dir(dir).map_or(0, |d| {
            d.filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".png"))
            })
            .count()
        })
    };
    assert_eq!(pictures(avmd.dir.root().join("vms").join(&id)), 0);
    cli.call("vm.force_stop", json!({"vm": "t"})).unwrap();
    let e = cli.call("vm.screen", json!({"vm": "t"})).unwrap_err();
    assert!(e.to_string().contains("\"t\" is stopped"), "{e}");
}

/// The same as steps of a suite, with a secret and the pictures of the
/// report.
#[test]
#[ignore = "starts QEMU: set AVM_TEST_QEMU_DIR"]
fn a_suite_types_and_its_report_shows_the_pictures() {
    let qemu = PathBuf::from(std::env::var_os("AVM_TEST_QEMU_DIR").expect("AVM_TEST_QEMU_DIR"));
    let avmd = TestAvmd::start("scs", Some(&qemu));
    avmd.without_disk_floor();
    let iso = avmd.data_dir().join("..").join("typing.iso");
    std::fs::write(&iso, typing_iso()).unwrap();
    let mut cli = avmd.client(ClientKind::Cli);
    let new = json!({"name": "typing", "guest_os": "linux", "iso": iso, "firmware": "bios",
                     "boot_menu_enter": false, "ready_text": BOOT_ISO_MESSAGE});
    let built = cli.call("template.create", new).unwrap();
    let started = Instant::now();
    loop {
        let show = json!({"template": built["id"]});
        let t = cli.call("template.show", show).unwrap();
        match t["state"].as_str().unwrap() {
            "ready" => break,
            "building" => assert!(started.elapsed() < Duration::from_secs(120)),
            _ => panic!("{t:#}"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let yaml = "schema: 4
name: typing
targets: [{template: typing, name: iso}]
env: {WORD: {value: 'pa5s w0rd', secret: true}}
steps:
  - {name: before, screenshot: before, when_still: true}
  - name: type
    when_still: true
    input: [{type: 'Hello <A-VM>: '}, {type: {secret: WORD}}, {wait: 200}, {keys: [shift-x]}]
  - {name: arrived, serial: 'Hello <A-VM>: pa5s w0rdX', timeout_secs: 20}
  - {name: key, keys: [y], when_still: true}
  - {name: after, screenshot: after, when_still: true}
  - {name: outside, input: [{click: [5000, 1]}], continue_on_failure: true}
  - {name: late, input: [{wait: 30000}], timeout_secs: 2}
";
    let started = Instant::now();
    let r = cli
        .call_streaming(
            "test.run",
            json!({"yaml": yaml, "wait": true}),
            Duration::from_secs(300),
            &mut |_| {},
        )
        .unwrap();
    eprintln!(
        "typing-suite {{\"seconds\": {:.1}}}",
        started.elapsed().as_secs_f64()
    );
    let steps = r["targets"][0]["steps"].as_array().unwrap();
    let results: Vec<_> = steps
        .iter()
        .map(|s| s["result"].as_str().unwrap())
        .collect();
    let want = ["pass", "pass", "pass", "pass", "pass", "fail", "fail"];
    assert_eq!(results, want, "{r:#}");
    let why = |i: usize| steps[i]["message"].as_str().unwrap();
    assert!(why(5).contains("[5000, 1] is outside"), "{}", why(5));
    assert!(why(6).contains("not finished within 2 s"), "{}", why(6));

    let dir = PathBuf::from(r["dir"].as_str().unwrap());
    let artifacts = dir.join("artifacts").join("0-iso");
    let picture = |name: &str| std::fs::read(artifacts.join(format!("screenshot-{name}.png")));
    let (before, after) = (picture("before").unwrap(), picture("after").unwrap());
    assert!(before.starts_with(b"\x89PNG") && before != after);
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let html = read("report.html");
    let embedded = html.matches("src=\"data:image/png;base64,").count();
    assert_eq!(embedded, 4, "before, after and two failures");
    let report: Value = serde_json::from_str(&read("report.json")).unwrap();
    assert_eq!(
        report["targets"][0]["pictures"][0],
        "artifacts/0-iso/screenshot-before.png"
    );
    // The guest echoed the secret; what A-VM wrote does not have it.
    let shown = cli.call("test.show", json!({"run": r["id"]})).unwrap();
    let logs = std::fs::read_dir(dir.join("logs").join("0-iso")).unwrap();
    let logs = logs.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap());
    let audit = cli.call("audit.list", json!({"limit": 200})).unwrap();
    for text in logs.chain([
        html,
        report.to_string(),
        shown.to_string(),
        audit.to_string(),
    ]) {
        assert!(!text.contains("pa5s"), "{text}");
    }
    let said = std::fs::read_to_string(dir.join("logs/0-iso/01-type.stdout")).unwrap();
    assert_eq!(said, "A-VM: 23 typed characters, 1 key press, 1 wait\n");
    if let Some(keep) = std::env::var_os("AVM_TEST_KEEP_SCREENS") {
        std::fs::copy(
            dir.join("report.html"),
            PathBuf::from(keep).join("typing.html"),
        )
        .unwrap();
    }

    // The word that appeared on the screen is found again in another VM.
    let suite_dir = Beside::new(&avmd, "-suite");
    let suite_dir = &suite_dir.0;
    let (hello, left, top) = cut_new_text(&before, &after, 5);
    // A-VM cuts it out of the picture that the run kept.
    let pictures = shown["targets"][0]["pictures"].as_array().unwrap();
    let is_after = |p: &&Value| p.as_str().unwrap().ends_with("screenshot-after.png");
    let kept = pictures.iter().find(is_after).unwrap();
    let file = suite_dir.join("hello.png");
    let cut = json!({"from": {"run": r["id"], "picture": kept},
        "area": [left, top, 45, 16], "file": file});
    let cut = cli.call("picture.cut", cut).unwrap();
    assert_eq!(cut["file"], json!(file));
    assert!(cut["places"].as_u64().unwrap() >= 1, "{}", cut["places"]);
    assert_eq!(png(&cut), std::fs::read(&file).unwrap());
    assert_eq!(pixels(&png(&cut)), pixels(&hello));
    let hello = png(&cut);
    // Its last letter alone is in what the firmware wrote, too.
    let o = json!({"from": {"run": r["id"], "picture": kept}, "area": [left + 36, top, 9, 16]});
    let o = cli.call("picture.cut", o).unwrap();
    eprintln!("cut: hello {}, o {}", cut["places"], o["places"]);
    assert!(o["places"].as_u64().unwrap() >= 2, "{}", o["places"]);
    assert!(o.get("file").is_none());
    let yaml = "schema: 4
name: finding
targets: [{template: typing, name: iso}]
steps:
  - {name: not yet, shows: hello.png, timeout_secs: 3, continue_on_failure: true}
  - {name: type, input: [{wait: 200}, {type: Hello}]}
  - {name: there, shows: hello.png, timeout_secs: 20}
  - {name: click, input: [{click: {picture: hello.png}}], timeout_secs: 20}
  - {name: twice, input: [{type: Hello}, {wait: 1000}, {click: {picture: hello.png}}]}
";
    let r = cli
        .call_streaming(
            "test.run",
            json!({"yaml": yaml, "base_dir": suite_dir, "wait": true}),
            Duration::from_secs(300),
            &mut |_| {},
        )
        .unwrap();
    let steps = r["targets"][0]["steps"].as_array().unwrap();
    let results: Vec<_> = steps
        .iter()
        .map(|s| s["result"].as_str().unwrap())
        .collect();
    assert_eq!(results, ["fail", "pass", "pass", "pass", "fail"], "{r:#}");
    let why = |i: usize| steps[i]["message"].as_str().unwrap();
    eprintln!("finding: {}\n{}", why(0), why(4));
    assert!(
        why(0).contains("not on the screen within 3 s"),
        "{}",
        why(0)
    );
    assert!(why(4).contains("is in 2 places"), "{}", why(4));
    let dir = PathBuf::from(r["dir"].as_str().unwrap());
    let kept = dir.join("artifacts/0-iso/screenshot-expected-not-yet.png");
    assert_eq!(std::fs::read(kept).unwrap(), hello);
    let log = |name: &str| std::fs::read_to_string(dir.join("logs/0-iso").join(name)).unwrap();
    let there = format!("A-VM: \"hello.png\" is at ({left}, {top})\n");
    assert_eq!(log("02-there.stdout"), there);
    let (x, y) = (left + 22, top + 8);
    assert!(
        log("03-click.stdout").contains(&format!("clicked at ({x}, {y})")),
        "{}",
        log("03-click.stdout")
    );
}
