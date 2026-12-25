// SPDX-License-Identifier: Apache-2.0

//! `picture_cut`: makes an excerpt that the step `shows` and clicks look for
//! (ADR-0044). The agent sees what it cut.

use serde_json::{Map, Value, json};

use super::{
    Ctx, Effect, Output, QUICK, Tool, ToolError, bool_arg, input, pick, reference, required,
};

pub(super) const CUT: Tool = Tool {
    name: "picture_cut",
    title: "Cut an excerpt out of a picture",
    description: "Cut a small part out of a picture of a VM's screen and save it as a PNG \
        file, for the step `shows` of a test suite and for clicks that aim at a picture. \
        The picture is one of a test run (`run`, and one of the `pictures` that test_show \
        lists) or one that you got of a running VM (`vm`, and the `picture_id` that came \
        with it; the last three of each VM are kept). The result has the excerpt as an \
        image and says in how many places the picture shows it: a click needs exactly \
        one. Without `file` nothing is saved, so you can try an area first. Cut the \
        inside of a window, not its edge, without the pointer and the text cursor, and \
        take enough with it that it is in one place, such as a tick together with its \
        text.",
    input_schema: cut_input,
    output_schema: cut_schema,
    effect: Effect::Destructive { idempotent: true },
    run: cut,
};

fn cut_input() -> Value {
    input(
        json!({
            "run": reference("test run"),
            "vm": reference("VM"),
            "picture": {
                "type": "string", "minLength": 1,
                "description": "With `run`, a path from the `pictures` of a target; with \
                    `vm`, a `picture_id`."
            },
            "area": {
                "type": "array", "items": { "type": "integer", "minimum": 0 },
                "minItems": 4, "maxItems": 4,
                "description": "[x, y, width, height] in pixels of the picture, from its \
                    top left corner; at least 8 x 8."
            },
            "file": {
                "type": "string", "minLength": 1,
                "description": "The PNG file to write, relative to your project directory, \
                    for example `pictures/saved.png` next to a suite. Missing folders are \
                    made. Without it nothing is saved."
            },
            "replace": {
                "type": "boolean",
                "description": "Replace the PNG file if it is there; default false."
            }
        }),
        &["picture", "area"],
    )
}

fn cut_schema() -> Value {
    json!({
        "type": "object",
        "description": "The excerpt itself is an image beside this value.",
        "properties": {
            "width": { "type": "integer" },
            "height": { "type": "integer" },
            "places": {
                "type": "integer",
                "description": "In how many places the picture shows the excerpt, up to \
                    100; missing if it took too long to count them."
            },
            "file": { "type": "string", "description": "Where it was saved." }
        },
        "required": ["width", "height"]
    })
}

fn cut(ctx: &mut Ctx<'_>, args: &Map<String, Value>) -> Result<Output, ToolError> {
    let picture = required(args, "picture");
    let from = match (args.get("run"), args.get("vm")) {
        (Some(run), None) => json!({ "run": run, "picture": picture }),
        (None, Some(vm)) => json!({ "vm": vm, "picture": picture }),
        _ => return Err(ToolError::new("give either `run` or `vm`")),
    };
    let mut params = json!({
        "from": from,
        "area": args.get("area"),
        "replace": bool_arg(args, "replace"),
    });
    if let Some(file) = args.get("file").and_then(Value::as_str) {
        params["file"] = json!(ctx.host_path(file, "file")?);
    }
    let done = ctx.call("picture.cut", params, QUICK)?;
    let places = match done["places"].as_u64() {
        Some(1) => "in one place of the picture".to_owned(),
        Some(n) => format!("in {n} places of the picture, so a click needs a larger one"),
        None => "in the picture; A-VM could not count in time in how many places".to_owned(),
    };
    let saved = match done["file"].as_str() {
        Some(file) => format!("saved as {file}"),
        None => "not saved".to_owned(),
    };
    Ok(Output {
        summary: format!(
            "the excerpt, {}x{} pixels, is {places}; {saved}",
            done["width"], done["height"]
        ),
        structured: Value::Object(pick(&done, &["width", "height", "places", "file"])),
        image: done["png_base64"].as_str().map(str::to_owned),
    })
}
