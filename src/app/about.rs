//! The About window: what TableRustin is, who made it, its licence, its
//! terms and privacy notes, and the third-party work it includes.

use eframe::egui::{self, RichText};

use super::theme;

pub const AUTHOR: &str = "ptkrisnaanggara";
pub const AUTHOR_URL: &str = "https://github.com/ptkrisnaanggara";
pub const REPO_URL: &str = "https://github.com/ptkrisnaanggara/TableRustin";
pub const WEBSITE_URL: &str = "https://ptkrisnaanggara.github.io/TableRustin/";
const RELEASES_URL: &str = "https://github.com/ptkrisnaanggara/TableRustin/releases";
const ISSUES_URL: &str = "https://github.com/ptkrisnaanggara/TableRustin/issues";

const LICENSE: &str = include_str!("../../LICENSE");
const TERMS: &str = include_str!("../../TERMS.md");
const NOTICES: &str = include_str!("../../THIRD_PARTY_NOTICES.md");
const INTER_LICENSE: &str = include_str!("../../assets/fonts/LICENSE-Inter.txt");
const MONO_LICENSE: &str = include_str!("../../assets/fonts/LICENSE-JetBrainsMono.txt");

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    About,
    License,
    Terms,
    Acknowledgements,
}

/// A crate from the notices table.
struct Crate {
    name: &'static str,
    version: &'static str,
    licence: &'static str,
    url: &'static str,
}

#[derive(Default)]
pub struct About {
    pub open: bool,
    tab: Tab,
    search: String,
    crates: Vec<Crate>,
}

impl About {
    pub fn show(&mut self) {
        self.open = true;
        self.tab = Tab::About;
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| super::keymap::pressed(i, super::keymap::Action::About)) {
            self.show();
        }
        if !self.open {
            return;
        }
        let mut close = false;
        let modal = theme::modal(ctx, egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.vertical_centered(|ui| {
                theme::segmented(
                    ui,
                    &mut self.tab,
                    &[
                        (Tab::About, "About"),
                        (Tab::License, "License"),
                        (Tab::Terms, "Terms & Privacy"),
                        (Tab::Acknowledgements, "Acknowledgements"),
                    ],
                );
            });
            ui.add_space(14.0);
            let height = 430.0;
            match self.tab {
                Tab::About => overview(ui, height),
                Tab::License => {
                    ui.label(RichText::new(
                        "TableRustin is free and open source under the MIT License.",
                    ));
                    ui.add_space(8.0);
                    theme::code_block(ui, LICENSE.trim(), height - 30.0);
                }
                Tab::Terms => document(ui, TERMS, height),
                Tab::Acknowledgements => self.acknowledgements(ui, height),
            }
            theme::dialog_buttons(ui, |ui| {
                if theme::primary_button(ui, "Done", true).clicked() {
                    close = true;
                }
                if theme::button(ui, "View on GitHub", true).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(REPO_URL));
                }
            });
        });
        if close || modal.should_close() {
            self.open = false;
        }
    }

    fn acknowledgements(&mut self, ui: &mut egui::Ui, height: f32) {
        if self.crates.is_empty() {
            self.crates = parse_crates(NOTICES);
        }
        let p = theme::pal(ui);
        egui::ScrollArea::vertical()
            .id_salt("ack-top")
            .max_height(188.0)
            .show(ui, |ui| {
                ui.label(theme::title("Fonts", 13.0));
                ui.label("Inter by The Inter Project Authors (SIL Open Font License 1.1) and JetBrains Mono by JetBrains (Apache License 2.0).");
                ui.horizontal(|ui| {
                    ui.collapsing("Inter licence", |ui| {
                        theme::code_block(ui, INTER_LICENSE.trim(), 160.0)
                    });
                    ui.collapsing("JetBrains Mono licence", |ui| {
                        theme::code_block(ui, MONO_LICENSE.trim(), 160.0)
                    });
                });
                ui.add_space(6.0);
                ui.label(theme::title("Icons", 13.0));
                ui.label("Database logos are adapted from Simple Icons (CC0 1.0) and remain trademarks of their owners. The fox logo and interface icons are original to TableRustin.");
                ui.add_space(6.0);
                ui.label(theme::title("DuckDB", 13.0));
                ui.label("The DuckDB engine (MIT License) is compiled into the app.");
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(theme::title(
                format!("Rust crates ({})", self.crates.len()),
                13.0,
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search crates or licences")
                        .desired_width(220.0),
                );
            });
        });
        ui.add_space(4.0);
        let q = self.search.trim().to_lowercase();
        let rows: Vec<&Crate> = self
            .crates
            .iter()
            .filter(|c| {
                q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.licence.to_lowercase().contains(&q)
            })
            .collect();
        let row_h = 20.0;
        egui::Frame::new()
            .fill(p.field)
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("ack-crates")
                    .auto_shrink([false, false])
                    .max_height(height - 248.0)
                    .show_rows(ui, row_h, rows.len(), |ui, range| {
                        for c in &rows[range] {
                            ui.horizontal(|ui| {
                                ui.set_height(row_h);
                                let left = egui::Layout::left_to_right(egui::Align::Center);
                                ui.allocate_ui_with_layout(egui::vec2(220.0, row_h), left, |ui| {
                                    ui.set_min_width(220.0);
                                    ui.hyperlink_to(RichText::new(c.name).monospace(), c.url);
                                });
                                ui.allocate_ui_with_layout(egui::vec2(80.0, row_h), left, |ui| {
                                    ui.set_min_width(80.0);
                                    ui.label(RichText::new(c.version).color(p.secondary));
                                });
                                ui.add(
                                    egui::Label::new(RichText::new(c.licence).small()).truncate(),
                                );
                            });
                        }
                    });
            });
    }
}

fn link(ui: &mut egui::Ui, text: &str, url: &str) {
    ui.hyperlink_to(text, url);
}

fn overview(ui: &mut egui::Ui, height: f32) {
    let p = theme::pal(ui);
    ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            theme::app_icon(ui, 96.0);
            ui.add_space(10.0);
            ui.label(theme::title("TableRustin", 22.0));
            ui.label(
                RichText::new(format!(
                    "Version {} · {} {}",
                    env!("CARGO_PKG_VERSION"),
                    platform(),
                    std::env::consts::ARCH
                ))
                .color(p.secondary),
            );
            ui.add_space(12.0);
            ui.label(
                "A fast, native database client for SQL and NoSQL databases: \
                 PostgreSQL, MySQL, MariaDB, SQL Server, SQLite, DuckDB, ClickHouse, \
                 Snowflake, Cloudflare D1, LibSQL, CockroachDB, Redshift, Greenplum, \
                 SingleStore, Redis and MongoDB.",
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let w = ui.available_width();
                let text = format!("Created by {AUTHOR}");
                let galley_w = 150.0;
                ui.add_space(((w - galley_w) / 2.0).max(0.0));
                ui.label(RichText::new("Created by").color(p.secondary));
                ui.hyperlink_to(RichText::new(AUTHOR).strong(), AUTHOR_URL)
                    .on_hover_text(text);
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Copyright © 2026 {AUTHOR}. Released under the MIT License."
                ))
                .color(p.secondary),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let w = ui.available_width();
                ui.add_space(((w - 400.0) / 2.0).max(0.0));
                link(ui, "Website", WEBSITE_URL);
                ui.label(RichText::new("·").color(p.tertiary));
                link(ui, "Source code", REPO_URL);
                ui.label(RichText::new("·").color(p.tertiary));
                link(ui, "Releases", RELEASES_URL);
                ui.label(RichText::new("·").color(p.tertiary));
                link(ui, "Report an issue", ISSUES_URL);
            });
            ui.add_space(16.0);
            ui.label(
                RichText::new(
                    "No account, no telemetry: TableRustin only connects to the databases, \
                     SSH hosts and backup destinations you set up. Saved passwords are \
                     encrypted on this computer.",
                )
                .size(12.0)
                .color(p.secondary),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "TableRustin is an independent project, not affiliated with or endorsed by \
                     the makers of the databases it connects to. Their names and logos are \
                     trademarks of their owners.",
                )
                .size(12.0)
                .color(p.tertiary),
            );
        });
    });
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// Shows a small Markdown document: headings, paragraphs and bullets, with
/// links reduced to their text.
fn document(ui: &mut egui::Ui, text: &str, height: f32) {
    let p = theme::pal(ui);
    egui::ScrollArea::vertical()
        .id_salt("about-doc")
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            for block in blocks(text) {
                match block {
                    Block::Heading(level, t) => {
                        ui.add_space(if level == 1 { 0.0 } else { 10.0 });
                        ui.label(theme::title(t, if level == 1 { 17.0 } else { 14.0 }));
                        ui.add_space(4.0);
                    }
                    Block::Para(t) => {
                        let color = if t.starts_with("Last updated") {
                            p.secondary
                        } else {
                            p.text
                        };
                        ui.label(RichText::new(t).color(color));
                        ui.add_space(6.0);
                    }
                    Block::Bullet(t) => {
                        ui.horizontal_top(|ui| {
                            ui.add_space(4.0);
                            ui.label(RichText::new("•").color(p.secondary));
                            ui.add(egui::Label::new(t).wrap());
                        });
                        ui.add_space(3.0);
                    }
                }
            }
        });
}

#[derive(Debug, PartialEq)]
enum Block {
    Heading(usize, String),
    Para(String),
    Bullet(String),
}

/// Splits Markdown into headings, paragraphs and bullets. Continuation
/// lines join the block above them.
fn blocks(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            open = false;
            continue;
        }
        if let Some(h) = t.strip_prefix('#') {
            let level = 1 + h.chars().take_while(|&c| c == '#').count();
            out.push(Block::Heading(
                level,
                plain(h.trim_start_matches('#').trim()),
            ));
            open = false;
        } else if let Some(b) = t.strip_prefix("- ") {
            out.push(Block::Bullet(plain(b)));
            open = true;
        } else if open {
            match out.last_mut() {
                Some(Block::Para(s) | Block::Bullet(s)) => {
                    s.push(' ');
                    s.push_str(&plain(t));
                }
                _ => out.push(Block::Para(plain(t))),
            }
        } else {
            out.push(Block::Para(plain(t)));
            open = true;
        }
    }
    out
}

/// Strips emphasis and turns `[text](url)` into `text` and `<url>` into `url`.
fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(['[', '<', '*']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(t) = tail.strip_prefix('[') {
            if let (Some(close), true) = (t.find("]("), true) {
                if let Some(end) = t[close..].find(')') {
                    out.push_str(&t[..close]);
                    rest = &t[close + end + 1..];
                    continue;
                }
            }
            out.push('[');
            rest = t;
        } else if let Some(t) = tail.strip_prefix('<') {
            match t.find('>') {
                Some(end) if t[..end].starts_with("http") => {
                    out.push_str(&t[..end]);
                    rest = &t[end + 1..];
                }
                _ => {
                    out.push('<');
                    rest = t;
                }
            }
        } else {
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Reads the crate table of THIRD_PARTY_NOTICES.md.
fn parse_crates(text: &'static str) -> Vec<Crate> {
    text.lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.strip_prefix("| [")?.split(" | ").collect();
            let [first, version, licence] = cells.as_slice() else {
                return None;
            };
            let (name, url) = first.split_once("](")?;
            Some(Crate {
                name,
                url: url.strip_suffix(')')?,
                version,
                licence: licence.strip_suffix(" |")?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_blocks_join_lines_and_strip_links() {
        let b = blocks("# Title\n\nSome text\nmore [here](https://x.y).\n\n- **one**\n  two\n- <https://a.b>\n## Next");
        assert_eq!(
            b,
            vec![
                Block::Heading(1, "Title".into()),
                Block::Para("Some text more here.".into()),
                Block::Bullet("one two".into()),
                Block::Bullet("https://a.b".into()),
                Block::Heading(2, "Next".into()),
            ]
        );
    }

    #[test]
    fn notices_list_every_crate() {
        let crates = parse_crates(NOTICES);
        assert!(crates.len() > 100);
        assert!(crates
            .iter()
            .any(|c| c.name == "egui" && !c.licence.is_empty()));
        assert!(crates.iter().all(|c| c.url.starts_with("http")));
    }

    #[test]
    fn terms_and_license_name_the_author() {
        assert!(LICENSE.contains(AUTHOR));
        assert!(TERMS.contains(AUTHOR));
    }
}
