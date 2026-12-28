//! A task system with one store for all projects, plain card numbers (a child's ID says nothing about its parent), other
//! words for every status, and a tool, `card`, of which the coordinator may only run some commands. State:
//! `$MU_MOCK_DIR/cards.json`, `{"boards": {"<ws>": "<prefix>"}, "cards": [{no, board, name, ...}]}`.
use mu_core::provider::{Icon, Provider};
use mu_core::task_system::*;
use serde_json::{json, Value};

pub struct MockTasks;

const COLUMNS: [(&str, &str); 4] = [("open", "todo"), ("in_progress", "doing"), ("blocked", "stuck"), ("closed", "done")];

/// The user's name on the cards.
const ME: &str = "me";

fn state() -> Result<Value, String> {
    let v = crate::load("cards.json")?;
    Ok(if v.is_null() { json!({"boards": {}, "cards": []}) } else { v })
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

fn column(status: &str) -> &str {
    COLUMNS.iter().find(|(s, _)| *s == status).map_or(status, |(_, c)| c)
}

fn task(c: &Value) -> Task {
    let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
    let o = |k: &str| c[k].as_str().map(String::from);
    let lines = |k: &str| c[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>();
    let col = s("column");
    Task {
        id: s("no"),
        title: s("name"),
        description: s("text"),
        acceptance: s("done_when"),
        notes: lines("log").join("\n"),
        kind: s("type"),
        status: COLUMNS.iter().find(|(_, c)| *c == col).map_or(col.clone(), |(s, _)| s.to_string()),
        labels: lines("tags"),
        metadata: c["extra"].clone(),
        assignee: Assignee::of(&[s("who")], ME),
        parent: o("under"),
        blocked_by: lines("after"),
        created_at: o("made"),
        updated_at: o("touched"),
        closed_at: o("finished"),
        close_reason: o("result"),
        record: c.clone(),
        ..Default::default()
    }
}

fn cards(ws: &str) -> Result<Vec<Value>, String> {
    let st = state()?;
    if st["boards"][ws].is_null() {
        return Err(format!("card failed: no board for {ws}"));
    }
    Ok(st["cards"].as_array().into_iter().flatten().filter(|c| c["board"] == ws).cloned().collect())
}

impl Provider for MockTasks {
    fn id(&self) -> &'static str {
        "cards"
    }
    fn name(&self) -> &'static str {
        "Cards"
    }
    fn icon(&self) -> Icon {
        crate::ICON
    }
}

impl TaskSystem for MockTasks {
    fn program(&self) -> &'static str {
        "card"
    }
    fn find(&self, here: &Here) -> Found {
        match state() {
            Ok(st) if st["boards"][&here.ws].is_null() => Found::No,
            Ok(_) => Found::Yes(here.ws.clone()),
            Err(e) => Found::Unknown(e),
        }
    }
    fn existing(&self, ws: &str) -> Result<Option<String>, String> {
        Ok(state()?["boards"][ws].as_str().map(String::from))
    }
    fn setup(&self, ws: &str, s: &Setup) -> Result<(), String> {
        let mut st = state()?;
        st["boards"][ws] = json!(s.prefix);
        crate::save("cards.json", &st)
    }
    fn setup_step(&self, ws: &str, s: &Setup) -> String {
        format!("card board {} for {ws}", s.prefix)
    }
    fn list(&self, ws: &str) -> Result<Vec<Task>, String> {
        Ok(cards(ws)?.iter().map(task).collect())
    }
    fn show(&self, ws: &str, id: &str) -> Result<Option<Task>, String> {
        Ok(cards(ws)?.iter().find(|c| c["no"] == id).map(task))
    }
    fn comments(&self, ws: &str, id: &str) -> Result<Vec<Comment>, String> {
        let c = cards(ws)?.into_iter().find(|c| c["no"] == id).ok_or("card failed: no such card")?;
        Ok(c["said"].as_array().into_iter().flatten().map(|x| Comment { author: "someone".into(), created_at: String::new(), text: x.as_str().unwrap_or("").into() }).collect())
    }
    fn create(&self, ws: &str, t: &NewTask) -> Result<String, String> {
        cards(ws)?;
        let mut st = state()?;
        let list = st["cards"].as_array_mut().ok_or("cards.json is damaged")?;
        let no = format!("k{}", 100 + list.len());
        let mut card = self.create_record(ws, t);
        for (k, v) in
            [("no", json!(no)), ("board", json!(ws)), ("column", json!("todo")), ("who", json!(ME)), ("log", json!([])), ("said", json!([])), ("made", json!(now())), ("touched", json!(now()))]
        {
            card[k] = v;
        }
        list.push(card);
        crate::save("cards.json", &st)?;
        Ok(no)
    }
    fn create_record(&self, _: &str, t: &NewTask) -> Value {
        json!({"name": t.title, "type": "task", "text": t.description, "done_when": t.acceptance, "tags": t.labels, "under": t.parent, "due": t.due, "extra": t.metadata})
    }
    fn write(&self, ws: &str, id: &str, w: &Write) -> Result<(), String> {
        let mut st = state()?;
        let c = st["cards"].as_array_mut().into_iter().flatten().find(|c| c["board"] == ws && c["no"] == id).ok_or("card failed: no such card")?;
        let push = |v: &mut Value, x: &str| v.as_array_mut().unwrap().push(json!(x));
        match w {
            Write::Update(u) => {
                if u.assign {
                    if c["who"].is_string() {
                        return Err("card failed: somebody has it".into());
                    }
                    c["who"] = json!(ME);
                }
                if let Some(s) = u.status {
                    c["column"] = json!(column(s));
                }
                for (k, v) in &u.metadata {
                    c["extra"][k] = json!(v);
                }
                c["tags"].as_array_mut().unwrap().retain(|t| !u.remove_labels.iter().any(|l| t == l));
                u.add_labels.iter().for_each(|l| push(&mut c["tags"], l));
                u.note.iter().for_each(|n| push(&mut c["log"], n));
            }
            Write::Comment(text) => push(&mut c["said"], text),
            Write::WaitFor(other) => {
                if !c["after"].is_array() {
                    c["after"] = json!([]);
                }
                push(&mut c["after"], other);
            }
            Write::Reopen => (c["column"], c["finished"], c["result"]) = (json!("todo"), Value::Null, Value::Null),
            Write::Close(why) => (c["column"], c["finished"], c["result"]) = (json!("done"), json!(now()), json!(why)),
        }
        c["touched"] = json!(now());
        crate::save("cards.json", &st)
    }
    fn show_command(&self, _: &str, id: &str) -> String {
        format!("card show {id}")
    }
    fn search_commands(&self, _: &str, words: &str) -> Vec<String> {
        vec![format!("card show --like \"{words}\"")]
    }
    fn depends_command(&self, _: &str, id: &str, blocker: &str) -> String {
        format!("card new link {id} --after {blocker}")
    }
    fn write_command(&self, _: &str, id: &str, w: &Write) -> String {
        format!("card edit {id} {w:?}")
    }
    fn coordinator_may(&self, args: &[String]) -> bool {
        args.first().is_some_and(|a| ["show", "new"].contains(&a.as_str()))
    }
    fn agent_commands(&self) -> &'static [&'static str] {
        &["card show", "card edit"]
    }
}
