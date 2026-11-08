# Open questions

Questions only the owner can answer: preference, policy, authorization or scope. Engineering choices are the implementer's, and the owner can object to any of them. Reply by number ("Q45: yes"); new questions continue from Q47.

Once answered, a question leaves this file. Its answer goes where it applies: behaviour into [DESIGN](DESIGN.md) (marked "(owner)" when it constrains the design), anything Demi won't do into [SCOPE](SCOPE.md), and priorities into [ROADMAP](ROADMAP.md). The numbered decision log (Q1–Q44, Defaults A–AA, Rounds 1–13) was retired on 2026-11-07; read it with `jj file show -r omnxqrzr- docs/OPEN-QUESTIONS.md`.

## Open

Q45 and Q46 are outstanding owner decisions tracked in the remainder of M3 ([ROADMAP](ROADMAP.md)).

- **Q45 · M2 exit.** M2 exits when you adopt the director workflow for daily work. You have worked through a director on Demi itself since 2026-11-04. Call M2 done, or name what's missing? M2-14 step 8 (desktop notification) was never run.
- **Q46 · Running status on a send's receipt.** Today a send to an idle agent returns when Pi accepts the prompt, but the row stays `idle` until Pi's `agent_start` a moment later. The TUI spinner and `demi ls` lag slightly, and about ten tests that wait for an idle row are latently load-sensitive (none fails today). The Pi codec could report `thinking` as soon as Pi's receipt says `started`, which changes the event stream agents and the TUI see. Make that change, or leave it?
