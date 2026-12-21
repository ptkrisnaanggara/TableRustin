// Starter Plugin for TableRustin. See PLUGINS.md for everything a script can use.

// A cell action. `ctx.value` is the cell's text, or () for NULL.
// Returning `edits` stages the change; it is only written after you review
// and commit it.
fn slugify(ctx) {
    if ctx.value == () { return #{ message: "The cell is NULL." }; }
    let slug = "";
    let dash = false;
    for ch in ctx.value.to_lower().chars() {
        if (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') {
            slug += ch;
            dash = false;
        } else if !dash && slug.len() > 0 {
            slug += "-";
            dash = true;
        }
    }
    if slug.ends_with("-") { slug = slug.sub_string(0, slug.len() - 1); }
    #{ edits: [#{ row: ctx.row_index, column: ctx.column_index, value: slug }] }
}

// A formatter gets the stored text and returns what to show, or () to show
// the value unchanged.
fn length(value) {
    "" + value.len() + " characters"
}

// An exporter gets every row and returns the whole file.
fn semicolon_csv(ctx) {
    let field = |v| {
        if v == () { return ""; }
        let s = v;
        if s.contains(";") || s.contains("\"") || s.contains("\n") {
            s.replace("\"", "\"\"");
            s = "\"" + s + "\"";
        }
        s
    };
    let lines = [ctx.columns.map(field).join(";")];
    for row in ctx.rows { lines.push(row.map(field).join(";")); }
    lines.join("\n") + "\n"
}
