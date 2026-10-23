//! `demo` writes out/*.txt snapshots; `demo --tui <pi|claude|dense>` is the interactive viewer
//! (mouse click / enter toggles a tool row, `,`/`.` move focus, j/k/wheel scroll, q quits).
mod fixtures;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use s5b_render::model::ItemBody;
use s5b_render::{StreamingMarkdown, TranscriptView, markdown};
use std::fmt::Write as _;

fn plain(lines: &[Line]) -> String {
    let mut o = String::new();
    for l in lines {
        let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        writeln!(o, "{}", t.trim_end()).unwrap();
    }
    o
}
fn sgr(c: Color, bg: bool) -> String {
    let b = if bg { 10 } else { 0 };
    match c {
        Color::Rgb(r, g, bl) => format!("{};2;{r};{g};{bl}", 38 + b),
        Color::Indexed(i) => format!("{};5;{i}", 38 + b),
        Color::Reset => format!("{}", 39 + b),
        c => {
            let base = [
                Color::Black,
                Color::Red,
                Color::Green,
                Color::Yellow,
                Color::Blue,
                Color::Magenta,
                Color::Cyan,
                Color::Gray,
            ];
            let bright = [
                Color::DarkGray,
                Color::LightRed,
                Color::LightGreen,
                Color::LightYellow,
                Color::LightBlue,
                Color::LightMagenta,
                Color::LightCyan,
                Color::White,
            ];
            match base.iter().position(|x| *x == c) {
                Some(i) => format!("{}", 30 + b + i as u8),
                None => format!(
                    "{}",
                    90 + b + bright.iter().position(|x| *x == c).unwrap_or(7) as u8
                ),
            }
        }
    }
}
fn ansi(lines: &[Line]) -> String {
    let mut o = String::new();
    for l in lines {
        for sp in &l.spans {
            let st: Style = l.style.patch(sp.style);
            let mut codes = vec![];
            if let Some(c) = st.fg {
                codes.push(sgr(c, false));
            }
            if let Some(c) = st.bg {
                codes.push(sgr(c, true));
            }
            for (m, c) in [
                (Modifier::BOLD, "1"),
                (Modifier::DIM, "2"),
                (Modifier::ITALIC, "3"),
                (Modifier::UNDERLINED, "4"),
                (Modifier::REVERSED, "7"),
                (Modifier::CROSSED_OUT, "9"),
            ] {
                if st.add_modifier.contains(m) {
                    codes.push(c.into());
                }
            }
            if codes.is_empty() {
                o.push_str(&sp.content);
            } else {
                write!(o, "\x1b[{}m{}\x1b[0m", codes.join(";"), sp.content).unwrap();
            }
        }
        o.push('\n');
    }
    o
}
fn write(name: &str, lines: &[Line], w: usize) {
    let over = lines.iter().filter(|l| l.width() > w).count();
    println!(
        "{name}: {} rows, max width {}, over-width rows {over}",
        lines.len(),
        lines.iter().map(Line::width).max().unwrap_or(0)
    );
    assert_eq!(over, 0, "snapshot violates physical-row invariant");
    std::fs::write(format!("out/{name}.txt"), plain(lines)).unwrap();
    std::fs::write(format!("out/{name}.ansi.txt"), ansi(lines)).unwrap();
}
fn tool_ids(v: &TranscriptView) -> Vec<u64> {
    v.items
        .iter()
        .filter(|i| matches!(i.body, ItemBody::Tool(_)))
        .map(|i| i.id)
        .collect()
}

fn snapshots() {
    std::fs::create_dir_all("out").unwrap();
    for lang in ["rs", "rs", "ts", "py", "sh", "toml", "md"] {
        let t = std::time::Instant::now();
        s5b_render::highlight::highlight("fn x() { let a = \"s\"; } // c\n", lang);
        println!("first-use highlight {lang}: {:?}", t.elapsed());
    }
    let t0 = std::time::Instant::now();
    let mut n = 0;
    for (fx, items) in [
        ("pi", fixtures::pi as fn() -> _),
        ("claude", fixtures::claude),
        ("dense", fixtures::dense),
    ] {
        for w in [100usize, 40] {
            for (mode, expanded) in [("collapsed", false), ("expanded", true)] {
                let mut v = TranscriptView::new(items());
                v.show_thinking = expanded;
                if expanded {
                    v.expanded = tool_ids(&v).into_iter().collect();
                }
                let lines = v.layout(w).to_vec();
                write(&format!("{fx}-{mode}-w{w}"), &lines, w);
                n += 1;
            }
        }
    }
    println!(
        "{n} transcript renders (incl. file writes): {:?}",
        t0.elapsed()
    );
    let t = std::time::Instant::now();
    for _ in 0..10 {
        for w in [100, 40] {
            let mut v = TranscriptView::new(fixtures::dense());
            v.expanded = tool_ids(&v).into_iter().collect();
            v.layout(w);
        }
    }
    println!("20 cold dense-expanded layouts: {:?}", t.elapsed());
    let big: String = (1..=60)
        .map(|i| format!("fn f{i}() -> u32 {{ {i} }}\n"))
        .collect();
    let t = std::time::Instant::now();
    for _ in 0..10 {
        s5b_render::highlight::highlight(&big, "rs");
    }
    println!("10x highlight 60-line rust: {:?}", t.elapsed());
    let t = std::time::Instant::now();
    for _ in 0..10 {
        markdown(fixtures::FINAL_MD, 100);
    }
    println!("10x markdown FINAL_MD w100: {:?}", t.elapsed());
    let t = std::time::Instant::now();
    for _ in 0..10 {
        tui_markdown::from_str("| a | b |\n|---|---|\n| 1 | 2 |\n\n- x\n- y\n");
    }
    println!("10x tui-markdown table+list (no code): {:?}", t.elapsed());

    // Streaming: 9-byte deltas; rows already frozen must never change; final == one-shot.
    for w in [100usize, 40] {
        let src = fixtures::FINAL_MD;
        let mut sm = StreamingMarkdown::new(w);
        let (mut log, mut frozen_prev, mut unstable, mut frames) =
            (String::new(), Vec::<String>::new(), 0, 0);
        let cuts: Vec<usize> = (0..src.len())
            .step_by(9)
            .chain([src.len()])
            .filter(|i| src.is_char_boundary(*i))
            .collect();
        for win in cuts.windows(2) {
            let frame = sm.push(&src[win[0]..win[1]]);
            let cur: Vec<String> = plain(&frame).lines().map(str::to_string).collect();
            if cur.len() < frozen_prev.len() || cur[..frozen_prev.len()] != frozen_prev[..] {
                unstable += 1;
            }
            frozen_prev = cur[..sm.stable_rows().min(cur.len())].to_vec();
            frames += 1;
            if frames % 8 == 0 || win[1] == src.len() {
                writeln!(
                    log,
                    "---- frame {frames} (+{:?}) stable_rows={}",
                    &src[win[0]..win[1]],
                    sm.stable_rows()
                )
                .unwrap();
                log.push_str(&plain(&frame));
            }
        }
        let same = sm.frame() == markdown(src, w) && sm.finish() == markdown(src, w);
        writeln!(log, "==== {frames} frames; frames where frozen rows changed: {unstable}; final frame == one-shot (text+styles): {same}").unwrap();
        println!("streaming w{w}: {frames} frames, unstable {unstable}, final==oneshot {same}");
        assert_eq!(unstable, 0);
        assert!(same);
        std::fs::write(format!("out/streaming-w{w}.txt"), log).unwrap();
    }

    for w in [100usize, 40] {
        let t = std::time::Instant::now();
        let lines = markdown(fixtures::MERMAID_MD, w);
        println!("mermaid w{w}: {:?}", t.elapsed());
        write(&format!("mermaid-w{w}"), &lines, w);
    }

    // Scripted interaction: the same code paths the TUI uses, driven by synthetic clicks/keys.
    let mut log = String::new();
    let (w, h) = (100usize, 30usize);
    let mut v = TranscriptView::new(fixtures::dense());
    v.layout(w);
    let snap = |v: &mut TranscriptView, what: &str, log: &mut String| {
        v.layout(w);
        writeln!(log, "==== {what}").unwrap();
        for (y, l) in v.visible(h).iter().enumerate() {
            writeln!(log, "{y:2}│{}", plain(std::slice::from_ref(l)).trim_end()).unwrap();
        }
    };
    snap(&mut v, "initial (all collapsed)", &mut log);
    for y in [0usize, 1, 3, 5] {
        writeln!(log, "hit(y={y}) = {:?}", v.hit(y)).unwrap();
    }
    v.click(5);
    snap(&mut v, "click y=5 (edit row) -> expanded", &mut log);
    v.focus_step(true, h);
    v.focus_step(true, h);
    v.toggle_focused();
    snap(
        &mut v,
        "'.' '.' enter -> next rows (focus moves, expand bash)",
        &mut log,
    );
    v.click(5);
    snap(
        &mut v,
        "click y=5 again (inside edit block) -> collapsed",
        &mut log,
    );
    std::fs::write("out/interaction-script.txt", log).unwrap();
    println!("wrote out/interaction-script.txt");
}

fn tui(which: &str) -> std::io::Result<()> {
    use crossterm::event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, MouseButton, MouseEventKind,
    };
    use crossterm::execute;
    use ratatui::widgets::Paragraph;
    let items = match which {
        "pi" => fixtures::pi(),
        "claude" => fixtures::claude(),
        _ => fixtures::dense(),
    };
    let mut v = TranscriptView::new(items);
    let mut term = ratatui::init();
    execute!(std::io::stdout(), EnableMouseCapture)?;
    let res = (|| -> std::io::Result<()> {
        loop {
            let area = term.size()?;
            let (w, h) = (area.width as usize, area.height as usize);
            v.layout(w);
            v.scroll = v.scroll.min(v.max_scroll(h));
            let rows = v.visible(h).to_vec();
            term.draw(|f| f.render_widget(Paragraph::new(rows), f.area()))?;
            match event::read()? {
                Event::Key(k) => match k.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('j') | KeyCode::Down => v.scroll += 1,
                    KeyCode::Char('k') | KeyCode::Up => v.scroll = v.scroll.saturating_sub(1),
                    KeyCode::Char('.') => v.focus_step(true, h),
                    KeyCode::Char(',') => v.focus_step(false, h),
                    KeyCode::Char('t') => v.show_thinking = !v.show_thinking,
                    KeyCode::Enter => v.toggle_focused(),
                    _ => {}
                },
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::Down(MouseButton::Left)
                        if (m.column as usize) < w && (m.row as usize) < h =>
                    {
                        v.click(m.row as usize);
                    }
                    MouseEventKind::ScrollDown => v.scroll += 3,
                    MouseEventKind::ScrollUp => v.scroll = v.scroll.saturating_sub(3),
                    _ => {}
                },
                _ => {}
            }
        }
    })();
    execute!(std::io::stdout(), DisableMouseCapture)?;
    ratatui::restore();
    res
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--tui") {
        tui(args.get(2).map(String::as_str).unwrap_or("dense")).unwrap();
    } else {
        snapshots();
    }
}
