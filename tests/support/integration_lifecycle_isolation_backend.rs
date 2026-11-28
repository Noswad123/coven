//! Inert agent-directory transport: record argv/cwd/PATH, never run pane programs.
use std::{env, fs::OpenOptions, io::Write};

fn quote(value: &str) -> String {
    let mut output = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if character < ' ' => {
                output.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => output.push(character),
        }
    }
    output.push('"');
    output
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let mode = env::var("ISOLATION_MODE").expect("explicit isolation mode");
    let transcript = format!(
        "{{\"argv\":[{}],\"cwd\":{},\"path\":{}}}\n",
        arguments
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(","),
        quote(env::current_dir().unwrap().to_str().unwrap()),
        quote(&env::var("PATH").expect("explicit fixture PATH")),
    );
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(env::var_os("ISOLATION_TRANSCRIPT").expect("explicit transcript"))
        .unwrap()
        .write_all(transcript.as_bytes())
        .unwrap();

    match arguments.first().map(String::as_str) {
        Some("has-session") => std::process::exit(i32::from(mode == "team")),
        Some("list-panes") => {
            if mode == "stop" {
                println!("%1");
            } else {
                std::process::exit(1);
            }
        }
        Some("split-window") => println!("%1"),
        _ => match arguments.get(..2).map(|a| (a[0].as_str(), a[1].as_str())) {
            Some(("workspace", "list")) => {
                let workspaces = if mode == "team" {
                    String::new()
                } else {
                    format!(
                        "{{\"workspace_id\":\"w1\",\"label\":{}}}",
                        quote(&env::var("ISOLATION_LABEL").expect("explicit workspace label")),
                    )
                };
                println!("{{\"result\":{{\"workspaces\":[{workspaces}]}}}}");
            }
            Some(("workspace", "create")) => println!(
                "{{\"result\":{{\"workspace\":{{\"workspace_id\":\"w1\"}},\"root_pane\":{{\"pane_id\":\"p0\"}},\"tab\":{{\"tab_id\":\"t0\"}}}}}}"
            ),
            Some(("tab", "create")) => {
                println!("{{\"result\":{{\"root_pane\":{{\"pane_id\":\"p1\"}}}}}}")
            }
            Some(("tab", "list")) => {
                let tabs = if mode == "stop" {
                    "{\"workspace_id\":\"w1\",\"tab_id\":\"t1\",\"label\":\"agent-implementer\"}"
                } else {
                    ""
                };
                println!("{{\"result\":{{\"tabs\":[{tabs}]}}}}");
            }
            Some(("pane", "list")) => {
                println!("{{\"result\":{{\"panes\":[{{\"tab_id\":\"t1\",\"pane_id\":\"p1\"}}]}}}}")
            }
            _ => println!("{{}}"),
        },
    }
}
