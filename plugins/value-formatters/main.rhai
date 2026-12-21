// Value Formatters: built-in TableRustin plugin.
//
// A formatter gets the cell's text and returns what to show instead, or ()
// to show the value as it is. The stored value never changes.

fn unix_time(v) {
    let n = try_int(v);
    if n == () { return (); }
    // Seconds until the year 5138, milliseconds after.
    if n.abs() < 100000000000 { format_unix(n) } else { format_unix_ms(n) }
}

fn base64(v) {
    base64_decode(v)
}

fn json(v) {
    json_pretty(v)
}

fn bytes(v) {
    let n = try_float(v);
    if n == () { return (); }
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let i = 0;
    while n.abs() >= 1024.0 && i < units.len() - 1 {
        n /= 1024.0;
        i += 1;
    }
    if i == 0 { return "" + n.to_int() + " B"; }
    let s = "" + (n * 10.0).round() / 10.0;
    if s.ends_with(".0") { s = s.sub_string(0, s.len() - 2); }
    s + " " + units[i]
}

fn thousands(v) {
    let t = v;
    t.trim();
    let sign = "";
    if t.starts_with("-") { sign = "-"; t = t.sub_string(1); }
    let parts = t.split(".");
    let whole = parts[0];
    if whole.is_empty() { return (); }
    for c in whole.chars() { if c < '0' || c > '9' { return (); } }
    let out = "";
    let n = whole.len();
    for i in 0..n {
        if i > 0 && (n - i) % 3 == 0 { out += ","; }
        out += whole.sub_string(i, 1);
    }
    if parts.len() > 1 { out += "." + parts[1]; }
    sign + out
}

fn masked(v) {
    let n = v.len();
    if n <= 4 { return "••••"; }
    let at = v.index_of('@');
    if at > 1 {
        return v.sub_string(0, 1) + "•••" + v.sub_string(at);
    }
    "•••• " + v.sub_string(n - 4)
}
