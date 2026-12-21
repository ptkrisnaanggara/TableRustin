// Data Tools: built-in TableRustin plugin.
//
// Every action receives `ctx`, a map with: engine, engine_name, table,
// schema, table_sql, columns, rows, and for cell/row actions also
// row_index, column_index, column, value and row (a map of column to value).

fn json_object(columns, row) {
    let parts = [];
    for i in 0..columns.len() {
        parts.push(json_string(columns[i]) + ": " + json_string(row[i]));
    }
    "{ " + parts.join(", ") + " }"
}

fn insert_sql(ctx, row) {
    let cols = [];
    for c in ctx.columns { cols.push(sql_ident(c)); }
    let vals = [];
    for v in row { vals.push(sql_quote(v)); }
    "INSERT INTO " + ctx.table_sql + " (" + cols.join(", ") + ") VALUES (" + vals.join(", ") + ");"
}

fn copy_literal(ctx) {
    #{ copy: sql_quote(ctx.value), message: "Copied the value as a SQL literal." }
}

fn upper_case(ctx) {
    if ctx.value == () { return #{ message: "The cell is NULL." }; }
    #{ edits: [#{ row: ctx.row_index, column: ctx.column_index, value: ctx.value.to_upper() }] }
}

fn lower_case(ctx) {
    if ctx.value == () { return #{ message: "The cell is NULL." }; }
    #{ edits: [#{ row: ctx.row_index, column: ctx.column_index, value: ctx.value.to_lower() }] }
}

fn trim_column(ctx) {
    let edits = [];
    let c = ctx.column_index;
    for r in 0..ctx.rows.len() {
        let v = ctx.rows[r][c];
        if v != () {
            let t = v;
            t.trim();
            if t != v { edits.push(#{ row: r, column: c, value: t }); }
        }
    }
    if edits.is_empty() { return #{ message: "No value in " + ctx.column + " has extra spaces." }; }
    #{ edits: edits }
}

fn copy_row_json(ctx) {
    let row = ctx.rows[ctx.row_index];
    #{ copy: json_object(ctx.columns, row), message: "Copied the row as JSON." }
}

fn copy_insert(ctx) {
    #{ copy: insert_sql(ctx, ctx.rows[ctx.row_index]), message: "Copied an INSERT statement." }
}

fn open_update(ctx) {
    let row = ctx.rows[ctx.row_index];
    // Match on the primary key; without one, on the first column.
    let keys = ctx.keys;
    if keys.is_empty() { keys = [ctx.columns[0]]; }
    let sets = [];
    let wheres = [];
    for i in 0..ctx.columns.len() {
        let c = ctx.columns[i];
        let pair = sql_ident(c) + " = " + sql_quote(row[i]);
        if keys.contains(c) { wheres.push(pair); } else { sets.push("    " + pair); }
    }
    if sets.is_empty() { return #{ message: "Every column is part of the key." }; }
    #{ query: "UPDATE " + ctx.table_sql + "\nSET\n" + sets.join(",\n") + "\nWHERE " + wheres.join(" AND ") + ";" }
}

fn copy_rows_json(ctx) {
    let items = [];
    for row in ctx.rows { items.push("  " + json_object(ctx.columns, row)); }
    #{ copy: "[\n" + items.join(",\n") + "\n]", message: "Copied " + ctx.rows.len() + " row(s) as JSON." }
}

fn copy_rows_insert(ctx) {
    let lines = [];
    for row in ctx.rows { lines.push(insert_sql(ctx, row)); }
    #{ copy: lines.join("\n"), message: "Copied " + ctx.rows.len() + " INSERT statement(s)." }
}

// Guesses a plausible value from the column name, for a made-up person.
// Columns it cannot guess are left out, so the database fills in their
// defaults (such as an id).
fn sample_value(name, person) {
    let n = name.to_lower();
    if n.contains("email") {
        return person.first.to_lower() + "." + person.last.to_lower() + person.number + "@example.com";
    }
    if n == "name" || n.contains("full_name") || n.contains("customer") { return person.first + " " + person.last; }
    if n.contains("first") { return person.first; }
    if n.contains("last") || n.contains("surname") { return person.last; }
    if n.contains("user") { return person.first.to_lower() + person.number; }
    if n.contains("city") { return rand_pick(["Jakarta", "Lisbon", "Osaka", "Denver", "Nairobi", "Oslo"]); }
    if n.contains("country") { return rand_pick(["ID", "PT", "JP", "US", "KE", "NO"]); }
    if n.contains("phone") { return "+1 555 " + rand_int(100, 999) + " " + rand_int(1000, 9999); }
    if n.contains("status") { return rand_pick(["active", "pending", "archived"]); }
    if n.contains("price") || n.contains("amount") || n.contains("total") {
        return "" + rand_int(1, 499) + "." + rand_int(10, 99);
    }
    if n.contains("qty") || n.contains("quantity") || n.contains("count") || n.contains("stock") {
        return "" + rand_int(1, 50);
    }
    if n.ends_with("_at") || n.contains("date") || n.contains("time") {
        return "2026-" + rand_pick(["01", "03", "05", "08", "11"]) + "-" + rand_int(10, 28) + " " + rand_int(10, 23) + ":00:00";
    }
    if n.contains("title") || n.contains("product") {
        return rand_pick(["Desk Lamp", "Travel Mug", "Notebook", "Headphones", "Backpack"]);
    }
    if n.starts_with("is_") || n.starts_with("has_") { return rand_pick(["true", "false"]); }
    ()
}

fn sample_rows(ctx) {
    let rows = [];
    let first = ["Ava", "Liam", "Maya", "Noah", "Sari", "Budi", "Lena", "Omar", "Yuki", "Iris"];
    let last = ["Hart", "Wijaya", "Novak", "Okafor", "Silva", "Tan", "Berg", "Kaur"];
    for i in 0..10 {
        let person = #{ first: rand_pick(first), last: rand_pick(last), number: rand_int(1, 99) };
        let row = #{};
        for c in ctx.columns {
            if ctx.keys.contains(c) { continue; }
            let v = sample_value(c, person);
            if v != () { row[c] = v; }
        }
        rows.push(row);
    }
    if rows[0].is_empty() {
        return #{ message: "None of the column names suggest sample values." };
    }
    #{ new_rows: rows, message: "Added 10 sample rows. Review them before you commit." }
}
