// Export Formats: built-in TableRustin plugin.
//
// An exporter gets `ctx` (table, columns, rows, engine) and returns the
// whole file as text.

fn md_cell(v) {
    if v == () { return "*NULL*"; }
    let s = v;
    s.replace("|", "\\|");
    s.replace("\n", "<br>");
    s
}

fn markdown(ctx) {
    let lines = [];
    lines.push("| " + ctx.columns.map(|c| md_cell(c)).join(" | ") + " |");
    lines.push("|" + ctx.columns.map(|c| " --- ").join("|") + "|");
    for row in ctx.rows {
        lines.push("| " + row.map(|v| md_cell(v)).join(" | ") + " |");
    }
    lines.join("\n") + "\n"
}

fn html(ctx) {
    let out = "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>" + html_escape(ctx.table) + "</title>\n";
    out += "<style>body{font:14px system-ui,sans-serif;margin:24px}table{border-collapse:collapse}";
    out += "th,td{border:1px solid #ccc;padding:4px 8px;text-align:left}th{background:#f3f3f3}td.null{color:#999;font-style:italic}</style>\n";
    out += "</head>\n<body>\n<h1>" + html_escape(ctx.table) + "</h1>\n<table>\n<tr>";
    for c in ctx.columns { out += "<th>" + html_escape(c) + "</th>"; }
    out += "</tr>\n";
    for row in ctx.rows {
        out += "<tr>";
        for v in row {
            if v == () { out += "<td class=\"null\">NULL</td>"; } else { out += "<td>" + html_escape(v) + "</td>"; }
        }
        out += "</tr>\n";
    }
    out + "</table>\n</body>\n</html>\n"
}

fn xml_name(name) {
    let out = "";
    for c in name.chars() {
        if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_' || c == '-' {
            out += c;
        } else {
            out += "_";
        }
    }
    if out.is_empty() || (out[0] >= '0' && out[0] <= '9') || out[0] == '-' { out = "_" + out; }
    out
}

fn xml(ctx) {
    let out = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<" + xml_name(ctx.table) + ">\n";
    for row in ctx.rows {
        out += "  <row>\n";
        for i in 0..ctx.columns.len() {
            let tag = xml_name(ctx.columns[i]);
            if row[i] == () {
                out += "    <" + tag + " null=\"true\"/>\n";
            } else {
                out += "    <" + tag + ">" + xml_escape(row[i]) + "</" + tag + ">\n";
            }
        }
        out += "  </row>\n";
    }
    out + "</" + xml_name(ctx.table) + ">\n"
}

fn tsv_cell(v) {
    if v == () { return "\\N"; }
    let s = v;
    s.replace("\\", "\\\\");
    s.replace("\t", "\\t");
    s.replace("\n", "\\n");
    s.replace("\r", "\\r");
    s
}

fn tsv(ctx) {
    let lines = [ctx.columns.map(|c| tsv_cell(c)).join("\t")];
    for row in ctx.rows { lines.push(row.map(|v| tsv_cell(v)).join("\t")); }
    lines.join("\n") + "\n"
}
