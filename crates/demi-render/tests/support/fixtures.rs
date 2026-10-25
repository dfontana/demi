// Normalized-item fixtures ported from spikes/s5-render (S1 Pi/Claude sessions) plus one
// "dense" transcript covering every collapsed tool kind.
use demi_render::model::*;

fn s(x: &str) -> String {
    x.to_string()
}
pub fn tool(
    name: &str,
    kind: ToolKind,
    params: &str,
    status: ToolStatus,
    output: Vec<ToolOut>,
) -> ItemBody {
    ItemBody::Tool(Tool {
        name: s(name),
        kind,
        params: s(params),
        status,
        output,
        summary: None,
    })
}
fn with_summary(b: ItemBody, sum: &str) -> ItemBody {
    match b {
        ItemBody::Tool(mut t) => {
            t.summary = Some(s(sum));
            ItemBody::Tool(t)
        }
        b => b,
    }
}
pub fn items(bodies: Vec<ItemBody>) -> Vec<Item> {
    bodies
        .into_iter()
        .enumerate()
        .map(|(i, body)| Item {
            id: i as u64 + 1,
            rev: 0,
            body,
        })
        .collect()
}

pub const RANGE_OLD: &str = "export function range(n: number): number[] {\n  const out: number[] = [];\n  for (let i = 0; i <= n; i++) {\n    out.push(i);\n  }\n  return out;\n}\n";
pub const FINAL_MD: &str = "## Done\n\nFixed the loop bound in `src/range.ts`:\n\n```ts\nfor (let i = 0; i < n; i++) {\n  out.push(i);\n}\n```\n\n| Check | Before | After |\n|---|---|---|\n| `range(3).length` | 4 | 3 |\n| tests passing | 6/7 | **7/7** |\n\nNo other call sites depend on the inclusive behaviour (see [the docs](https://example.com/range)):\n\n- `src/cli.ts` uses `range(n - 1)`\n- `src/grid.ts` builds rows with `Array.from`, which is long enough to wrap at narrow widths\n  1. nested ordered item";
pub const NPM_OUT: &str = "> spike@1.0.0 test\n> node --test range\n\n▶ range\n  ✔ returns n items (0.4ms)\n  ✔ empty for 0 (0.1ms)\n  ✔ handles 1 (0.1ms)\n  ✔ handles 10 (0.1ms)\n  ✔ is ascending (0.1ms)\n  ✔ starts at 0 (0.1ms)\n  ✔ no duplicates (0.1ms)\n▶ range (1.2ms)\nℹ tests 7\nℹ pass 7\nℹ fail 0";

pub fn pi() -> Vec<Item> {
    use {ToolKind::*, ToolStatus::*};
    items(vec![
        ItemBody::User(s("Fix the off-by-one in `src/range.ts` and run the tests.")),
        ItemBody::Assistant(vec![
            Block::Thinking {
                text: s(
                    "The user mentions an off-by-one. I should read the file first, then edit the loop bound.",
                ),
                redacted: false,
            },
            Block::Text(s("Let me look at the file first.")),
        ]),
        tool(
            "read",
            Read,
            "src/range.ts",
            Done,
            vec![ToolOut::Text(s(RANGE_OLD))],
        ),
        ItemBody::Assistant(vec![Block::Text(s(
            "The loop uses `<=`, so `range(3)` yields four items. Fixing:",
        ))]),
        tool(
            "edit",
            Edit,
            "src/range.ts",
            Done,
            vec![ToolOut::Diff {
                path: "src/range.ts".into(),
                old: Some(s(RANGE_OLD)),
                new: RANGE_OLD.replace("i <= n", "i < n"),
            }],
        ),
        tool(
            "bash",
            Execute,
            "npm test -- range",
            Done,
            vec![ToolOut::Terminal {
                text: s(NPM_OUT),
                exit_code: Some(0),
            }],
        ),
        ItemBody::Assistant(vec![
            Block::Thinking {
                text: s("All seven tests pass. Summarise with a table."),
                redacted: false,
            },
            Block::Text(s(FINAL_MD)),
        ]),
    ])
}

pub fn claude() -> Vec<Item> {
    use {ToolKind::*, ToolStatus::*};
    let old = "def greet(name):\n    return f\"Hello {name}\"\n";
    items(vec![
        ItemBody::User(s("Rename the greeting and show me the test output.")),
        ItemBody::Assistant(vec![
            Block::Thinking {
                text: s("Need to edit greet.py then run pytest."),
                redacted: false,
            },
            Block::Text(s("I'll update `greet.py`.")),
        ]),
        tool(
            "Edit",
            Edit,
            "greet.py",
            Done,
            vec![ToolOut::Diff {
                path: "greet.py".into(),
                old: Some(s(old)),
                new: s("def greet(name: str) -> str:\n    return f\"Hi, {name}!\"\n"),
            }],
        ),
        tool(
            "Read",
            Read,
            "test_greet.py",
            Done,
            vec![ToolOut::Text(s(
                "from greet import greet\n\ndef test_greet():\n    assert greet(\"Ada\") == \"Hi, Ada!\"\n",
            ))],
        ),
        tool(
            "Bash",
            Execute,
            "pytest -q",
            Done,
            vec![ToolOut::Terminal {
                text: s(
                    ".                                                                        [100%]\n1 passed in 0.01s",
                ),
                exit_code: Some(0),
            }],
        ),
        tool(
            "linear.get_issue",
            Mcp,
            "id=DEM-12",
            Failed,
            vec![ToolOut::Text(s("MCP server 'linear' not connected"))],
        ),
        ItemBody::Assistant(vec![Block::Text(s(
            "Renamed and typed `greet`; **1 test passes**. The Linear lookup failed (server offline).",
        ))]),
    ])
}

/// Every collapsed kind in one burst, the shape most transcripts actually have.
pub fn dense() -> Vec<Item> {
    use {ToolKind::*, ToolStatus::*};
    let big_old: String = (1..=60)
        .map(|i| format!("fn f{i}() -> u32 {{ {i} }}\n"))
        .collect();
    let big_new = big_old
        .replace(
            "fn f7() -> u32 { 7 }",
            "fn f7() -> u32 {\n    // seven, now documented\n    7\n}",
        )
        .replace("fn f50()", "pub fn f50()");
    let cargo_out: String = (1..=80)
        .map(|i| format!("   Compiling crate-{i:02} v0.1.0 (/work/crates/crate-{i:02})\n"))
        .collect::<String>()
        + "error[E0308]: mismatched types\n  --> src/lib.rs:12:5\n   |\n12 |     \"seven\"\n   |     ^^^^^^^ expected `u32`, found `&str`\n";
    items(vec![
        ItemBody::User(s(
            "Audit the workspace for the f7 helper and document it, then build.",
        )),
        tool(
            "read",
            Read,
            "crates/demi-render/src/lib.rs",
            Done,
            vec![ToolOut::Text(big_old.clone())],
        ),
        tool(
            "grep",
            Search,
            "\"fn f7\" crates/ --type rust",
            Done,
            vec![ToolOut::Text(s(
                "crates/demi-render/src/lib.rs:7:fn f7() -> u32 { 7 }\ncrates/demi-tui/src/app.rs:88:    let x = f7();\ncrates/demid/src/main.rs:12:use demi_render::f7;",
            ))],
        ),
        tool(
            "glob",
            Search,
            "**/*.toml",
            Done,
            vec![ToolOut::Text(s(
                "Cargo.toml\ncrates/demi-render/Cargo.toml",
            ))],
        ),
        tool(
            "edit",
            Edit,
            "crates/demi-render/src/lib.rs",
            Done,
            vec![ToolOut::Diff {
                path: "crates/demi-render/src/lib.rs".into(),
                old: Some(big_old),
                new: big_new,
            }],
        ),
        tool(
            "write",
            Edit,
            "docs/f7.md",
            Done,
            vec![ToolOut::Diff {
                path: "docs/f7.md".into(),
                old: None,
                new: s("# f7\n\nReturns seven.\n"),
            }],
        ),
        tool(
            "bash",
            Execute,
            "cargo build --workspace --locked --all-targets 2>&1 | tail -200",
            Failed,
            vec![ToolOut::Terminal {
                text: cargo_out,
                exit_code: Some(101),
            }],
        ),
        with_summary(
            tool(
                "fetch",
                Fetch,
                "https://docs.rs/similar/3.2.0/similar/struct.TextDiff.html",
                Done,
                vec![ToolOut::Markdown(s(
                    "**TextDiff** — a text diffing utility.\n\n- `from_lines(old, new)`\n- `grouped_ops(n)`",
                ))],
            ),
            "200 · 41 KB",
        ),
        tool(
            "task",
            Delegate,
            "w3 \"fix the u32 mismatch in src/lib.rs\"",
            Running,
            vec![ToolOut::Markdown(s("w3 · 4 tools · editing src/lib.rs"))],
        ),
        tool(
            "linear.get_issue",
            Mcp,
            "id=DEM-12",
            Failed,
            vec![ToolOut::Text(s("MCP server 'linear' not connected"))],
        ),
        with_summary(
            tool(
                "todo",
                Todo,
                "3 items",
                Done,
                vec![ToolOut::Markdown(s(
                    "- [x] find f7\n- [x] document\n- [ ] green build",
                ))],
            ),
            "2/3 done",
        ),
        tool(
            "web_search",
            Other,
            "query=\"similar crate inline diff\"",
            Pending,
            vec![],
        ),
        ItemBody::Assistant(vec![Block::Text(s(
            "Build fails on `src/lib.rs:12`; delegated the fix to **w3**.",
        ))]),
    ])
}

pub const MERMAID_MD: &str = "Flow:\n\n```mermaid\nflowchart TD\n  A[User prompt] --> B{Harness?}\n  B -->|pi| C[Pi RPC]\n  B -->|claude| D[Claude stream-json]\n  C --> E[Normalized items]\n  D --> E\n```\n\nSequence:\n\n```mermaid\nsequenceDiagram\n  participant T as TUI\n  participant D as demid\n  participant P as Pi\n  T->>D: transcript.get\n  D->>P: get_messages\n  P-->>D: messages\n  D-->>T: items + cursor\n```\n\nBad input:\n\n```mermaid\nflowchart TD\n  A --> \n  ??? [[[\n```\n";
