//! Query plans: the EXPLAIN each engine offers, read into one kind of tree.

use serde_json::{Map, Value};

use crate::config::{DbKind, Engine};
use crate::db::ResultSet;
use crate::sql;

/// One step of a plan. Steps feed the one above them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub title: String,
    /// What the step works on: a table, an index, a condition.
    pub detail: Vec<(String, String)>,
    /// Rows the planner expects.
    pub rows: Option<f64>,
    /// Rows the step really returned, over all its loops.
    pub actual_rows: Option<f64>,
    /// This step's cost and time, without the steps below it.
    pub cost: Option<f64>,
    pub time_ms: Option<f64>,
    /// Reads a whole table, where an index might help.
    pub full_scan: bool,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub roots: Vec<Node>,
    /// The query was run, so times and row counts are real.
    pub analyzed: bool,
    /// The plan as the server wrote it.
    pub text: String,
}

impl Node {
    fn sum(&self, f: &dyn Fn(&Node) -> Option<f64>) -> Option<f64> {
        let below = self.children.iter().filter_map(|c| c.sum(f));
        f(self).into_iter().chain(below).reduce(|a, b| a + b)
    }
}

impl Plan {
    /// Whether shares are of the time taken rather than the estimated cost.
    pub fn by_time(&self) -> bool {
        self.total(&|n| n.time_ms).is_some()
    }

    fn total(&self, f: &dyn Fn(&Node) -> Option<f64>) -> Option<f64> {
        self.roots
            .iter()
            .filter_map(|r| r.sum(f))
            .reduce(|a, b| a + b)
            .filter(|t| *t > 0.0)
    }

    /// The part of the whole that one step takes, from 0 to 1.
    pub fn share(&self, n: &Node) -> Option<f64> {
        if let Some(total) = self.total(&|n| n.time_ms) {
            return Some(n.time_ms.unwrap_or(0.0) / total);
        }
        Some(n.cost? / self.total(&|n| n.cost)?)
    }
}

/// The statement that asks for a plan, or why there is none.
pub fn explain_sql(
    kind: DbKind,
    engine: Engine,
    mariadb: bool,
    stmt: &str,
    analyze: bool,
) -> Result<String, String> {
    let first = sql::first_keyword(stmt);
    let known = [
        "SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "VALUES", "TABLE",
        "FROM",
    ];
    if !known.contains(&first.as_str()) {
        return Err(format!(
            "There is no plan for a {first} statement. Put the cursor in a query."
        ));
    }
    if analyze && sql::is_write(kind, stmt) {
        return Err(
            "Measuring runs the statement, and this one may change data. Choose Show Plan instead."
                .into(),
        );
    }
    let no_analyze = || {
        Err(format!(
            "{} can only show the estimated plan.",
            engine.label()
        ))
    };
    Ok(match (kind, engine) {
        (_, Engine::CockroachDb | Engine::Redshift | Engine::SingleStore)
        | (DbKind::MsSql | DbKind::Snowflake, _) => {
            return Err(format!("Plans are not shown for {} yet.", engine.label()))
        }
        (DbKind::Postgres, _) if analyze => {
            format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {stmt}")
        }
        (DbKind::Postgres, _) => format!("EXPLAIN (FORMAT JSON) {stmt}"),
        (DbKind::MySql, _) if analyze && mariadb => format!("ANALYZE FORMAT=JSON {stmt}"),
        (DbKind::MySql, _) if analyze => format!("EXPLAIN ANALYZE {stmt}"),
        (DbKind::MySql, _) => format!("EXPLAIN FORMAT=JSON {stmt}"),
        (DbKind::Sqlite | DbKind::ClickHouse, _) if analyze => return no_analyze(),
        (DbKind::Sqlite, _) => format!("EXPLAIN QUERY PLAN {stmt}"),
        (DbKind::DuckDb, _) if analyze => format!("EXPLAIN (ANALYZE, FORMAT JSON) {stmt}"),
        (DbKind::DuckDb, _) => format!("EXPLAIN (FORMAT JSON) {stmt}"),
        (DbKind::ClickHouse, _) => {
            format!("EXPLAIN PLAN json = 1, indexes = 1, description = 1 {stmt}")
        }
        (DbKind::Redis | DbKind::MongoDb, _) => return Err("Not a SQL database.".into()),
    })
}

/// Whether the engine can run a query and report what each step took.
pub fn can_analyze(kind: DbKind) -> bool {
    matches!(kind, DbKind::Postgres | DbKind::MySql | DbKind::DuckDb)
}

/// Reads what the server answered.
pub fn parse(kind: DbKind, rs: &ResultSet, analyzed: bool) -> Result<Plan, String> {
    if kind == DbKind::Sqlite {
        return Ok(Plan {
            text: rs
                .rows
                .iter()
                .filter_map(|r| r.get(3).cloned().flatten())
                .collect::<Vec<_>>()
                .join("\n"),
            roots: sqlite(rs),
            analyzed: false,
        });
    }
    let text = rs
        .rows
        .iter()
        .filter_map(|r| r.last().cloned().flatten())
        .collect::<Vec<_>>()
        .join("\n");
    let roots = if text.trim_start().starts_with("->") {
        tree_text(&text)
    } else {
        let v: Value = serde_json::from_str(text.trim())
            .map_err(|e| format!("Could not read the plan ({e}):\n\n{text}"))?;
        match kind {
            DbKind::Postgres => each(&v, "Plan").iter().map(|p| postgres(p, 1.0)).collect(),
            DbKind::ClickHouse => each(&v, "Plan").iter().map(|p| clickhouse(p)).collect(),
            DbKind::DuckDb => duckdb(&v),
            _ => mysql(&v),
        }
    };
    if roots.is_empty() {
        return Err(format!("The server returned no plan.\n\n{text}"));
    }
    Ok(Plan {
        roots,
        analyzed,
        text: match serde_json::from_str::<Value>(text.trim()) {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or(text),
            Err(_) => text,
        },
    })
}

/// `v[key]`, or the same in each entry of the list `v`.
fn each<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    match v {
        Value::Array(a) => a.iter().filter_map(|x| x.get(key)).collect(),
        _ => v.get(key).into_iter().collect(),
    }
}

/// A number, also when written as text.
fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().trim_start_matches('~').parse().ok(),
        _ => None,
    }
}

/// A value as one line of text; `None` for objects and empty values.
fn plain(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.split_whitespace().collect::<Vec<_>>().join(" ")),
        Value::Number(_) | Value::Bool(_) => Some(v.to_string()),
        Value::Array(a) => a
            .iter()
            .map(plain)
            .collect::<Option<Vec<_>>>()
            .map(|l| l.join(", ")),
        Value::Null | Value::Object(_) => None,
    }
    .filter(|s| !s.is_empty())
}

fn details(o: &Value, keys: &[(&str, &str)]) -> Vec<(String, String)> {
    keys.iter()
        .filter_map(|(k, label)| Some((label.to_string(), plain(o.get(*k)?)?)))
        .collect()
}

/// What is left of a total once the steps below took theirs.
fn own(total: Option<f64>, below: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    total.map(|t| (t - below.flatten().sum::<f64>()).max(0.0))
}

// ---- PostgreSQL --------------------------------------------------------

/// `workers` is how many processes share the step: their times overlap.
fn postgres(p: &Value, workers: f64) -> Node {
    postgres_total(p, workers).0
}

/// The node, with its total cost and time including the steps below.
fn postgres_total(p: &Value, workers: f64) -> (Node, Option<f64>, Option<f64>) {
    let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("");
    let kind = text("Node Type");
    let mut title = kind.to_string();
    if !text("Join Type").is_empty() && text("Join Type") != "Inner" {
        title = format!("{title} ({})", text("Join Type"));
    }
    let table = text("Relation Name");
    if !table.is_empty() {
        title = format!("{title} on {table}");
        let alias = text("Alias");
        if !alias.is_empty() && alias != table {
            title = format!("{title} {alias}");
        }
    }
    let below = workers * num(p.get("Workers Launched")).map_or(1.0, |w| w + 1.0);
    let parts: Vec<_> = p
        .get("Plans")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| postgres_total(c, below))
        .collect();
    let loops = num(p.get("Actual Loops"));
    let cost = num(p.get("Total Cost"));
    let time = num(p.get("Actual Total Time"))
        .zip(loops)
        .map(|(t, l)| t * (l / workers).max(1.0_f64.min(l)));
    let node = Node {
        title,
        detail: details(
            p,
            &[
                ("Index Name", "Index"),
                ("Index Cond", "Index condition"),
                ("Hash Cond", "Join on"),
                ("Merge Cond", "Join on"),
                ("Join Filter", "Join filter"),
                ("Recheck Cond", "Recheck"),
                ("Filter", "Filter"),
                ("Rows Removed by Filter", "Removed by filter"),
                ("Sort Key", "Sort by"),
                ("Sort Method", "Sort method"),
                ("Group Key", "Group by"),
                ("CTE Name", "CTE"),
                ("Subplan Name", "Subplan"),
                ("Function Name", "Function"),
                ("Workers Launched", "Workers"),
                ("Actual Loops", "Loops"),
            ],
        ),
        rows: num(p.get("Plan Rows")),
        actual_rows: num(p.get("Actual Rows")).zip(loops).map(|(r, l)| r * l),
        cost: own(cost, parts.iter().map(|c| c.1)),
        time_ms: own(time, parts.iter().map(|c| c.2)),
        full_scan: kind == "Seq Scan",
        children: parts.into_iter().map(|c| c.0).collect(),
    };
    (node, cost, time)
}

// ---- MySQL and MariaDB -------------------------------------------------

fn mysql(v: &Value) -> Vec<Node> {
    if let Some(plan) = v.get("query_plan") {
        return vec![mysql_iterator(plan).0];
    }
    if v.get("operation").is_some() {
        return vec![mysql_iterator(v).0];
    }
    match v.as_object() {
        Some(o) => mysql_steps(o),
        None => Vec::new(),
    }
}

/// MySQL's newer JSON, which has one object per step.
fn mysql_iterator(v: &Value) -> (Node, Option<f64>, Option<f64>) {
    let parts: Vec<_> = v
        .get("inputs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(mysql_iterator)
        .collect();
    let loops = num(v.get("actual_loops")).unwrap_or(1.0);
    let cost = num(v.get("estimated_total_cost"));
    let time = num(v.get("actual_last_row_ms")).map(|t| t * loops);
    let title = v
        .get("operation")
        .and_then(plain)
        .unwrap_or_else(|| "Step".into());
    let node = Node {
        full_scan: title.starts_with("Table scan on"),
        title,
        detail: details(v, &[("index_name", "Index"), ("actual_loops", "Loops")]),
        rows: num(v.get("estimated_rows")),
        actual_rows: num(v.get("actual_rows")).map(|r| r * loops),
        cost: own(cost, parts.iter().map(|c| c.1)),
        time_ms: own(time, parts.iter().map(|c| c.2)),
        children: parts.into_iter().map(|c| c.0).collect(),
    };
    (node, cost, time)
}

/// The older JSON of MySQL, and MariaDB's: steps are objects and lists
/// nested under names such as `ordering_operation` or `nested_loop`.
fn mysql_steps(o: &Map<String, Value>) -> Vec<Node> {
    let mut out = Vec::new();
    for (key, v) in o {
        match v {
            Value::Object(_) if key == "cost_info" || key.starts_with("r_") => {}
            Value::Object(inner) if key == "table" => out.push(mysql_table(inner)),
            Value::Object(inner) => {
                let id = inner.get("select_id").and_then(plain);
                let children = mysql_steps(inner);
                let detail = details(
                    v,
                    &[
                        ("sort_key", "Sort by"),
                        ("group_by", "Group by"),
                        ("table_name", "Table"),
                        ("message", "Note"),
                        ("attached_condition", "Condition"),
                        ("having_condition", "Having"),
                        ("using_temporary_table", "Temporary table"),
                        ("using_filesort", "Sorted separately"),
                    ],
                );
                // Wrappers that say nothing only add depth.
                if detail.is_empty() && id.is_none() && children.len() <= 1 && key != "filesort" {
                    out.extend(children);
                    continue;
                }
                let title = match (key.as_str(), id) {
                    ("query_block", Some(id)) => format!("Query block {id}"),
                    _ => human(key),
                };
                out.push(Node {
                    title,
                    detail,
                    time_ms: num(inner.get("r_total_time_ms"))
                        .filter(|_| key != "query_block" && key != "temporary_table"),
                    children,
                    ..Default::default()
                });
            }
            Value::Array(list) => {
                let nodes: Vec<Node> = list
                    .iter()
                    .filter_map(Value::as_object)
                    .flat_map(mysql_steps)
                    .collect();
                if nodes.len() > 1 {
                    out.push(Node {
                        title: human(key),
                        children: nodes,
                        ..Default::default()
                    });
                } else {
                    out.extend(nodes);
                }
            }
            _ => {}
        }
    }
    out
}

fn mysql_table(o: &Map<String, Value>) -> Node {
    let v = Value::Object(o.clone());
    let name = v.get("table_name").and_then(plain).unwrap_or_default();
    let access = v.get("access_type").and_then(plain).unwrap_or_default();
    let how = match access.as_str() {
        "ALL" => "Full table scan",
        "index" => "Full index scan",
        "range" => "Index range scan",
        "ref" | "ref_or_null" => "Index lookup",
        "eq_ref" => "Unique index lookup",
        "const" | "system" => "Constant row",
        "" => "Read",
        other => other,
    };
    let info = v.get("cost_info");
    let part = |k: &str| num(info.and_then(|i| i.get(k)));
    let loops = num(v.get("r_loops")).unwrap_or(1.0);
    Node {
        title: format!("{how} on {name}"),
        detail: details(
            &v,
            &[
                ("key", "Index"),
                ("ref", "Compared with"),
                ("attached_condition", "Condition"),
                ("filtered", "Kept by condition (%)"),
                ("message", "Note"),
                ("r_loops", "Loops"),
            ],
        ),
        rows: num(v.get("rows_examined_per_scan")).or(num(v.get("rows"))),
        actual_rows: num(v.get("r_rows")).map(|r| r * loops),
        cost: match (part("read_cost"), part("eval_cost")) {
            (Some(r), Some(e)) => Some(r + e),
            _ => num(v.get("cost")),
        },
        time_ms: num(v.get("r_total_time_ms")),
        full_scan: access == "ALL",
        children: mysql_steps(o),
    }
}

/// "ordering_operation" -> "Ordering operation".
fn human(key: &str) -> String {
    let s = match key {
        "block-nl_join" => "block nested loop join".to_string(),
        _ => key.replace(['_', '-'], " "),
    };
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => s,
    }
}

/// MySQL's `->` tree, which EXPLAIN ANALYZE prints.
fn tree_text(text: &str) -> Vec<Node> {
    struct Line {
        depth: usize,
        node: Node,
        cost: Option<f64>,
        time: Option<f64>,
    }
    let mut lines: Vec<Line> = Vec::new();
    for l in text.lines() {
        let body = l.trim_start();
        let Some(body) = body.strip_prefix("->") else {
            // A condition may run over several lines.
            if let Some(last) = lines.last_mut() {
                last.node.title.push(' ');
                last.node.title.push_str(body.trim());
            }
            continue;
        };
        let at = |s: &str| body.find(s);
        let end = [
            at("  (cost="),
            at(" (cost="),
            at(" (actual "),
            at(" (never "),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(body.len());
        let (title, stats) = (body[..end].trim(), &body[end..]);
        let (planned, actual) = match stats.find("(actual ") {
            Some(i) => stats.split_at(i),
            None => (stats, ""),
        };
        let field = |s: &str, name: &str| -> Option<f64> {
            let from = s.find(name)? + name.len();
            let word = s[from..].split([' ', ')']).next()?;
            // `0.1..2.5`: the first row and the last.
            word.rsplit("..").next()?.parse().ok()
        };
        let loops = field(actual, "loops=").unwrap_or(1.0);
        lines.push(Line {
            depth: l.len() - l.trim_start().len(),
            cost: field(planned, "cost="),
            time: field(actual, "time=").map(|t| t * loops),
            node: Node {
                title: title.to_string(),
                detail: field(actual, "loops=")
                    .map(|l| ("Loops".to_string(), l.to_string()))
                    .into_iter()
                    .collect(),
                rows: field(planned, "rows="),
                actual_rows: field(actual, "rows=").map(|r| r * loops),
                full_scan: title.starts_with("Table scan on"),
                ..Default::default()
            },
        });
    }
    // From the last line up, every line takes the deeper ones after it.
    let mut done: Vec<Line> = Vec::new();
    while let Some(mut l) = lines.pop() {
        let mut below = Vec::new();
        while done.last().is_some_and(|d| d.depth > l.depth) {
            below.extend(done.pop());
        }
        l.node.cost = own(l.cost, below.iter().map(|b| b.cost));
        l.node.time_ms = own(l.time, below.iter().map(|b| b.time));
        l.node.children = below.into_iter().map(|b| b.node).collect();
        done.push(l);
    }
    done.reverse();
    done.into_iter().map(|l| l.node).collect()
}

// ---- SQLite ------------------------------------------------------------

/// Rows of (id, parent, unused, detail).
fn sqlite(rs: &ResultSet) -> Vec<Node> {
    fn below(rs: &ResultSet, parent: &str, depth: usize) -> Vec<Node> {
        if depth > 100 {
            return Vec::new();
        }
        (0..rs.rows.len())
            .filter(|&r| rs.cell(r, 1) == Some(parent))
            .map(|r| {
                let title = rs.cell(r, 3).unwrap_or_default().to_string();
                Node {
                    full_scan: title.starts_with("SCAN ")
                        && !title.contains(" USING ")
                        && !title.starts_with("SCAN CONSTANT")
                        && !title.contains("SUBQUERY"),
                    title,
                    children: below(rs, rs.cell(r, 0).unwrap_or("?"), depth + 1),
                    ..Default::default()
                }
            })
            .collect()
    }
    below(rs, "0", 0)
}

// ---- DuckDB ------------------------------------------------------------

fn duckdb(v: &Value) -> Vec<Node> {
    let list = match v {
        Value::Array(a) => a.iter().collect(),
        // The profile of a run wraps the plan in a node for the query.
        Value::Object(_) if v.get("operator_name").is_none() && v.get("name").is_none() => v
            // It is called `operator` since DuckDB 1.5.
            .get("operator")
            .or_else(|| v.get("children"))
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default(),
        _ => vec![v],
    };
    list.into_iter()
        .flat_map(|n| {
            let name = duck_text(n, "operator_name")
                .or_else(|| duck_text(n, "name"))
                .unwrap_or_default();
            let children: Vec<Node> = n
                .get("children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(duckdb)
                .collect();
            // Steps of the EXPLAIN itself, not of the query.
            if matches!(
                name.as_str(),
                "EXPLAIN_ANALYZE" | "RESULT_COLLECTOR" | "EXECUTE"
            ) {
                return children;
            }
            let extra = n.get("extra_info");
            let get = |k: &str| extra.and_then(|e| e.get(k));
            let table = get("Table").and_then(plain);
            let mut title = human(&name.to_lowercase());
            if let Some(t) = &table {
                title = format!("{title} on {t}");
            }
            vec![Node {
                title,
                detail: extra
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter(|(k, _)| *k != "Table" && *k != "Estimated Cardinality")
                    .filter_map(|(k, v)| Some((k.clone(), plain(v)?)))
                    .collect(),
                rows: num(get("Estimated Cardinality")),
                actual_rows: num(n.get("operator_cardinality")).or(num(n.get("intermediate_rows"))),
                cost: None,
                // In seconds.
                time_ms: num(n.get("operator_timing"))
                    .or(num(n.get("timing")))
                    .map(|s| s * 1000.0),
                full_scan: false,
                children,
            }]
        })
        .collect()
}

fn duck_text(v: &Value, key: &str) -> Option<String> {
    Some(v.get(key)?.as_str()?.trim().to_string()).filter(|s| !s.is_empty())
}

// ---- ClickHouse --------------------------------------------------------

fn clickhouse(p: &Value) -> Node {
    let mut detail = details(p, &[("Description", "About")]);
    for i in p
        .get("Indexes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let of = |k: &str| i.get(k).and_then(plain).unwrap_or_else(|| "?".into());
        detail.push((
            format!("{} index", of("Type")),
            format!(
                "{} of {} granules",
                of("Selected Granules"),
                of("Initial Granules")
            ),
        ));
    }
    Node {
        title: p
            .get("Node Type")
            .and_then(plain)
            .unwrap_or_else(|| "Step".into()),
        detail,
        children: p
            .get("Plans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(clickhouse)
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> ResultSet {
        ResultSet {
            columns: vec!["plan".into()],
            rows: vec![vec![Some(text.into())]],
            ..Default::default()
        }
    }

    #[test]
    fn postgres_times_are_per_step() {
        let plan = parse(
            DbKind::Postgres,
            &answer(
                r#"[{"Plan": {"Node Type": "Nested Loop", "Join Type": "Left", "Total Cost": 30.0,
                "Plan Rows": 5, "Actual Total Time": 10.0, "Actual Rows": 4, "Actual Loops": 1,
                "Plans": [
                  {"Node Type": "Seq Scan", "Relation Name": "orders", "Alias": "o", "Total Cost": 20.0,
                   "Plan Rows": 4, "Actual Total Time": 2.0, "Actual Rows": 4, "Actual Loops": 1,
                   "Filter": "(total > 5)"},
                  {"Node Type": "Index Scan", "Relation Name": "users", "Alias": "users",
                   "Index Name": "users_pkey", "Total Cost": 4.0, "Plan Rows": 1,
                   "Actual Total Time": 1.5, "Actual Rows": 1, "Actual Loops": 4}]},
                "Execution Time": 10.2}]"#,
            ),
            true,
        )
        .unwrap();
        let join = &plan.roots[0];
        assert_eq!(join.title, "Nested Loop (Left)");
        // 10 ms, less 2 ms and four loops of 1.5 ms.
        assert_eq!(join.time_ms, Some(2.0));
        assert_eq!(join.cost, Some(6.0));
        let scan = &join.children[0];
        assert_eq!(scan.title, "Seq Scan on orders o");
        assert!(scan.full_scan);
        assert_eq!(scan.detail[0], ("Filter".into(), "(total > 5)".into()));
        let index = &join.children[1];
        assert_eq!((index.time_ms, index.actual_rows), (Some(6.0), Some(4.0)));
        assert!(plan.by_time());
        assert_eq!(plan.share(index), Some(0.6));
    }

    /// Workers run side by side, so their loops do not add up.
    #[test]
    fn postgres_parallel() {
        let plan = parse(
            DbKind::Postgres,
            &answer(
                r#"[{"Plan": {"Node Type": "Gather", "Workers Launched": 2, "Actual Total Time": 12,
                "Actual Rows": 30, "Actual Loops": 1, "Plans": [{"Node Type": "Seq Scan",
                "Relation Name": "t", "Actual Total Time": 10, "Actual Rows": 10, "Actual Loops": 3}]}}]"#,
            ),
            true,
        )
        .unwrap();
        assert_eq!(plan.roots[0].time_ms, Some(2.0));
        assert_eq!(plan.roots[0].children[0].time_ms, Some(10.0));
        assert_eq!(plan.roots[0].children[0].actual_rows, Some(30.0));
    }

    /// Both samples are from MySQL's own article on the format.
    #[test]
    fn mysql_tree_and_new_json() {
        let tree = "-> Nested loop inner join  (cost=49828 rows=76470) (actual time=1.95..5182 rows=227103 loops=1)\n\
            \x20   -> Filter: ((orders.quantity > 1000) and (orders.item_id is not null))  (cost=23063 rows=76470) (actual time=1.82..1271 rows=227103 loops=1)\n\
            \x20       -> Table scan on orders  (cost=23063 rows=229432) (actual time=1.76..1135 rows=229376 loops=1)\n\
            \x20   -> Single-row index lookup on i using PRIMARY (id=orders.item_id)  (cost=0.25 rows=1) (actual time=0.0164..0.0164 rows=1 loops=227103)\n";
        let plan = parse(DbKind::MySql, &answer(tree), true).unwrap();
        assert_eq!(plan.roots.len(), 1);
        let join = &plan.roots[0];
        assert_eq!(join.title, "Nested loop inner join");
        assert_eq!(join.children.len(), 2);
        let filter = &join.children[0];
        assert!(filter.title.starts_with("Filter: ((orders"));
        assert_eq!(filter.time_ms, Some(136.0));
        assert!(filter.children[0].full_scan);
        assert_eq!(filter.children[0].actual_rows, Some(229376.0));
        let lookup = &join.children[1];
        assert_eq!(
            lookup.title,
            "Single-row index lookup on i using PRIMARY (id=orders.item_id)"
        );
        assert!((lookup.time_ms.unwrap() - 3724.5).abs() < 1.0);

        let json = r#"{"query": "...", "inputs": [{"operation": "Table scan on orders",
            "estimated_rows": 229432, "estimated_total_cost": 23063.45}],
            "operation": "Filter: (a)", "estimated_rows": 76469.6, "estimated_total_cost": 23063.45}"#;
        for text in [json.to_string(), format!("{{\"query_plan\": {json}}}")] {
            let plan = parse(DbKind::MySql, &answer(&text), false).unwrap();
            assert_eq!(plan.roots[0].cost, Some(0.0));
            assert!(plan.roots[0].children[0].full_scan);
        }
    }

    #[test]
    fn mysql_old_json() {
        let plan = parse(
            DbKind::MySql,
            &answer(
                r#"{"query_block": {"select_id": 1, "cost_info": {"query_cost": "5.0"},
                "ordering_operation": {"using_filesort": true, "nested_loop": [
                {"table": {"table_name": "o", "access_type": "ALL", "rows_examined_per_scan": 9,
                  "cost_info": {"read_cost": "1.0", "eval_cost": "0.5", "prefix_cost": "1.5"},
                  "used_columns": ["a", "b"], "attached_condition": "(`o`.`a` > 1)"}},
                {"table": {"table_name": "u", "access_type": "eq_ref", "key": "PRIMARY",
                  "rows_examined_per_scan": 1, "cost_info": {"read_cost": "3.0", "eval_cost": "0.5"}}}]}}}"#,
            ),
            false,
        )
        .unwrap();
        let block = &plan.roots[0];
        assert_eq!(block.title, "Query block 1");
        let order = &block.children[0];
        assert_eq!(order.title, "Ordering operation");
        let join = &order.children[0];
        assert_eq!(join.children[0].title, "Full table scan on o");
        assert_eq!(join.children[1].title, "Unique index lookup on u");
        assert_eq!(plan.share(&join.children[1]), Some(0.7));
        assert!(!plan.by_time());
    }

    #[test]
    fn what_can_be_explained() {
        let sql = |kind, engine, stmt, analyze| explain_sql(kind, engine, false, stmt, analyze);
        assert!(sql(DbKind::Postgres, Engine::Postgres, "DELETE FROM t", false).is_ok());
        let run = sql(DbKind::Postgres, Engine::Postgres, "DELETE FROM t", true);
        assert!(run.unwrap_err().contains("may change data"));
        assert!(sql(
            DbKind::Postgres,
            Engine::Postgres,
            "CREATE TABLE t (a int)",
            false
        )
        .is_err());
        assert!(sql(DbKind::Sqlite, Engine::Sqlite, "SELECT 1", true).is_err());
        assert!(sql(DbKind::MsSql, Engine::SqlServer, "SELECT 1", false).is_err());
        assert!(parse(DbKind::Postgres, &answer("no plan"), false).is_err());
    }
}
