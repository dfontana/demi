// Edge cases for the quality comparison: `cargo run --release --example edge`.
fn main() {
    let md = "# Title\n\n> A long blockquote line that must wrap at narrow widths and keep its marker.\n\n- [x] done task\n- [ ] open task with a fairly long description that wraps\n\n1. step one\n   ```sh\n   cargo build --workspace --locked\n   ```\n2. 漢字とemoji 🎉 mixed width text that wraps somewhere here\n\n| Name | Description | Default |\n|:--|:--|--:|\n| `scroll_margin` | Rows kept visible above/below the focused tool row when moving with , and . | 3 |\n| x | short | 1 |\n\nSee https://github.com/joshka/tui-markdown/blob/main/src/renderer/table.rs#L1-L200 for details.\n";
    for w in [40usize, 24] {
        println!("===== w{w}");
        for l in s5b_render::markdown(md, w) {
            let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            println!("{:>2}|{}", l.width(), t.trim_end());
        }
    }
}
