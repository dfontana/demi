//! Offscreen render of the S1 fixtures as normalized items at widths 100 and 40.
use demi_render::demi::*;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use std::fmt::Write as _;
use std::path::Path;

fn s(x: &str) -> String { x.to_string() }
fn tool(name: &str, kind: ToolKind, title: &str, params: &str, status: ToolStatus, output: Vec<ToolOut>) -> TranscriptItem {
    TranscriptItem::Tool { name: s(name), kind, title: s(title), params: s(params), status, output }
}

const RANGE_OLD: &str = "export function range(n: number): number[] {\n  const out: number[] = [];\n  for (let i = 0; i <= n; i++) {\n    out.push(i);\n  }\n  return out;\n}\n";
const FINAL_MD: &str = "## Done\n\nFixed the loop bound in `src/range.ts`:\n\n```ts\nfor (let i = 0; i < n; i++) {\n  out.push(i);\n}\n```\n\n| Check | Before | After |\n|---|---|---|\n| `range(3).length` | 4 | 3 |\n| tests passing | 6/7 | **7/7** |\n\nNo other call sites depend on the inclusive behaviour:\n\n- `src/cli.ts` uses `range(n - 1)`\n- `src/grid.ts` builds rows with `Array.from`, which is long enough to wrap at narrow widths\n  1. nested ordered item";
const NPM_OUT: &str = "> spike@1.0.0 test\n> node --test range\n\n▶ range\n  ✔ returns n items (0.4ms)\n  ✔ empty for 0 (0.1ms)\n  ✔ handles 1 (0.1ms)\n  ✔ handles 10 (0.1ms)\n  ✔ is ascending (0.1ms)\n  ✔ starts at 0 (0.1ms)\n  ✔ no duplicates (0.1ms)\n▶ range (1.2ms)\nℹ tests 7\nℹ pass 7\nℹ fail 0";

fn pi() -> Vec<TranscriptItem> {
    use {ToolKind::*, ToolStatus::*};
    vec![
        TranscriptItem::User { text: s("Fix the off-by-one in `src/range.ts` and run the tests.") },
        TranscriptItem::Assistant { blocks: vec![
            Block::Thinking { text: s("The user mentions an off-by-one. I should read the file first, then edit the loop bound."), redacted: false },
            Block::Text(s("Let me look at the file first.")) ] },
        tool("read", Read, "read src/range.ts", "{\"path\":\"src/range.ts\"}", Done, vec![ToolOut::Text(s(RANGE_OLD))]),
        TranscriptItem::Assistant { blocks: vec![Block::Text(s("The loop uses `<=`, so `range(3)` yields four items. Fixing:"))] },
        tool("edit", Edit, "edit src/range.ts", "", Done, vec![ToolOut::Diff { path: "src/range.ts".into(), old: Some(s(RANGE_OLD)), new: RANGE_OLD.replace("i <= n", "i < n") }]),
        tool("bash", Execute, "$ npm test -- range", "", Done, vec![ToolOut::Terminal { text: s(NPM_OUT), exit_code: Some(0) }]),
        TranscriptItem::Assistant { blocks: vec![
            Block::Thinking { text: s("All seven tests pass. Summarise with a table."), redacted: false },
            Block::Text(s(FINAL_MD)) ] },
    ]
}

fn claude() -> Vec<TranscriptItem> {
    use {ToolKind::*, ToolStatus::*};
    let old = "def greet(name):\n    return f\"Hello {name}\"\n";
    vec![
        TranscriptItem::User { text: s("Rename the greeting and show me the test output.") },
        TranscriptItem::Assistant { blocks: vec![
            Block::Thinking { text: s("Need to edit greet.py then run pytest."), redacted: false },
            Block::Text(s("I'll update `greet.py`.")) ] },
        tool("Edit", Edit, "edit greet.py", "", Done, vec![ToolOut::Diff { path: "greet.py".into(), old: Some(s(old)), new: s("def greet(name: str) -> str:\n    return f\"Hi, {name}!\"\n") }]),
        tool("Read", Read, "read test_greet.py", "", Done, vec![ToolOut::Text(s("from greet import greet\n\ndef test_greet():\n    assert greet(\"Ada\") == \"Hi, Ada!\"\n"))]),
        tool("Bash", Execute, "$ pytest -q", "", Done, vec![ToolOut::Terminal { text: s(".                                                                        [100%]\n1 passed in 0.01s"), exit_code: Some(0) }]),
        tool("linear.get_issue", Mcp, "", "id=DEM-12", Failed, vec![ToolOut::Text(s("MCP server 'linear' not connected"))]),
        TranscriptItem::Assistant { blocks: vec![Block::Text(s("Renamed and typed `greet`; **1 test passes**. The Linear lookup failed (server offline)."))] },
    ]
}

const MERMAID_MD: &str = "Flow:\n\n```mermaid\nflowchart TD\n  A[User prompt] --> B{Harness?}\n  B -->|pi| C[Pi RPC]\n  B -->|claude| D[Claude stream-json]\n  C --> E[Normalized items]\n  D --> E\n```\n\nSequence:\n\n```mermaid\nsequenceDiagram\n  participant T as TUI\n  participant D as demid\n  participant P as Pi\n  T->>D: transcript.get\n  D->>P: get_messages\n  P-->>D: messages\n  D-->>T: items + cursor\n```\n\nBad input:\n\n```mermaid\nflowchart TD\n  A --> \n  ??? [[[\n```\n";

fn plain(lines: &[Line]) -> String {
    let mut o = String::new();
    for l in lines { let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect(); writeln!(o, "{}", t.trim_end()).unwrap(); }
    o
}
fn sgr(c: Color, bg: bool) -> String {
    let b = if bg { 10 } else { 0 };
    match c {
        Color::Rgb(r, g, bl) => format!("{};2;{r};{g};{bl}", 38 + b),
        Color::Indexed(i) => format!("{};5;{i}", 38 + b),
        Color::Reset => format!("{}", 39 + b),
        c => { let i = [Color::Black, Color::Red, Color::Green, Color::Yellow, Color::Blue, Color::Magenta, Color::Cyan, Color::Gray].iter().position(|x| *x == c);
               match i { Some(i) => format!("{}", 30 + b + i as u8), None => { let j = [Color::DarkGray, Color::LightRed, Color::LightGreen, Color::LightYellow, Color::LightBlue, Color::LightMagenta, Color::LightCyan, Color::White].iter().position(|x| *x == c).unwrap_or(7); format!("{}", 90 + b + j as u8) } } }
    }
}
fn ansi(lines: &[Line]) -> String {
    let mut o = String::new();
    for l in lines {
        for sp in &l.spans {
            let st: Style = l.style.patch(sp.style);
            let mut codes = vec![];
            if let Some(c) = st.fg { codes.push(sgr(c, false)); }
            if let Some(c) = st.bg { codes.push(sgr(c, true)); }
            for (m, c) in [(Modifier::BOLD, "1"), (Modifier::DIM, "2"), (Modifier::ITALIC, "3"), (Modifier::UNDERLINED, "4"), (Modifier::CROSSED_OUT, "9")] { if st.add_modifier.contains(m) { codes.push(c.into()); } }
            if codes.is_empty() { o.push_str(&sp.content); } else { write!(o, "\x1b[{}m{}\x1b[0m", codes.join(";"), sp.content).unwrap(); }
        }
        o.push('\n');
    }
    o
}
fn check_width(name: &str, lines: &[Line], w: usize) {
    let over: Vec<_> = lines.iter().enumerate().filter(|(_, l)| l.width() > w).map(|(i, l)| (i, l.width())).collect();
    println!("{name}: {} lines, max width {}, over-width {:?}", lines.len(), lines.iter().map(Line::width).max().unwrap_or(0), over);
}
fn write(name: &str, lines: &[Line], w: usize) {
    check_width(name, lines, w);
    std::fs::write(format!("out/{name}.txt"), plain(lines)).unwrap();
    std::fs::write(format!("out/{name}.ansi.txt"), ansi(lines)).unwrap();
}

fn main() {
    let cwd = Path::new("/tmp/demi-s5-cwd");
    std::fs::create_dir_all("out").unwrap();
    for i in 0..2 { let t = std::time::Instant::now(); markdown("```rust\nfn x() {}\n```", 80, cwd); println!("highlighted code block call {i}: {:?}", t.elapsed()); }
    let t0 = std::time::Instant::now();
    for (fx, items) in [("pi", pi()), ("claude", claude())] {
        for w in [100u16, 40] {
            for (mode, expanded) in [("collapsed", false), ("expanded", true)] {
                let o = RenderOpts { width: w, cwd, expanded, show_thinking: expanded };
                let lines: Vec<Line> = items.iter().flat_map(|i| render_item(i, &o)).collect();
                write(&format!("{fx}-{mode}-w{w}"), &lines, w as usize);
            }
        }
    }
    println!("8 transcript renders: {:?}", t0.elapsed());

    // Streaming: feed FINAL_MD in 9-byte deltas; check that frozen prefixes never change.
    for w in [100usize, 40] {
        let mut sm = StreamingMarkdown::new(w, cwd);
        let (mut log, mut prev, mut unstable, mut frames) = (String::new(), Vec::<String>::new(), 0, 0);
        let bytes: Vec<usize> = (0..FINAL_MD.len()).step_by(9).chain([FINAL_MD.len()]).filter(|i| FINAL_MD.is_char_boundary(*i)).collect();
        for win in bytes.windows(2) {
            let frame = sm.push(&FINAL_MD[win[0]..win[1]]);
            let cur: Vec<String> = plain(&frame).lines().map(str::to_string).collect();
            let keep = prev.len().saturating_sub(3); // earlier rows other than the tail block
            if cur.len() < keep || cur[..keep] != prev[..keep] { unstable += 1; }
            frames += 1;
            if frames % 6 == 0 || win[1] == FINAL_MD.len() { writeln!(log, "---- frame {frames} (+{:?})", &FINAL_MD[win[0]..win[1]]).unwrap(); log.push_str(&plain(&frame)); }
            prev = cur;
        }
        let same = plain(&sm.frame()) == plain(&sm.finish());
        writeln!(log, "==== {frames} frames; frames where earlier rows changed: {unstable}; final frame == one-shot render: {same}").unwrap();
        println!("streaming w{w}: {frames} frames, unstable {unstable}, final==oneshot {same}");
        std::fs::write(format!("out/streaming-w{w}.txt"), log).unwrap();
    }

    let tag = if cfg!(feature = "merman") { "merman" } else { "codex-mermaid" };
    for w in [100usize, 40] {
        let t = std::time::Instant::now();
        let lines = markdown(MERMAID_MD, w, cwd);
        println!("mermaid {tag} w{w}: {:?}", t.elapsed());
        write(&format!("mermaid-{tag}-w{w}"), &lines, w);
    }
    #[cfg(feature = "merman")]
    for bad in ["flowchart TD\n  A --> \n  ??? [[[\n", "pie title x\n \"a\": 1\n", "graph LR\nA-->B"] {
        println!("merman raw on {bad:?}: {:?}", demi_render::demi::mermaid::render_text(bad, 40).map(|t| t.lines().count()));
    }
}
