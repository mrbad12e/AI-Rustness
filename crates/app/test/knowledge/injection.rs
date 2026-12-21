use super::*;

#[test]
fn an_entry_with_a_summary_injects_only_the_summary() {
    // This is the change that makes a detailed memory affordable: the prompt
    // carries the one-liner, the file keeps the detail.
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add_full(
            "project",
            "gotcha",
            "SYMPTOM: bwrap fails on mktemp. CAUSE: /tmp is not bound. FIX: add --bind /tmp /tmp.",
            "crates/tools/src/sandbox.rs",
            None,
            "bwrap needs `--bind /tmp /tmp` or cargo test fails on mktemp",
        )
        .unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(block.contains("needs `--bind /tmp /tmp`"), "{block}");
    // The detailed body stays out of the prompt, which is the point.
    assert!(!block.contains("SYMPTOM"), "{block}");
    assert!(block.contains("crates/tools/src/sandbox.rs"), "{block}");
}

#[test]
fn an_entry_without_a_summary_falls_back_to_its_first_sentence() {
    // Every file written before `summary:` existed has to keep working.
    let dir = project();
    let memory = memory_for(&dir);
    memory
        .add(
            "project",
            "fact",
            "The store crate needs no network. The full suite takes 90s.",
            "",
            None,
        )
        .unwrap();
    let block = store::render_memory_block(&memory.all());
    assert!(
        block.contains("The store crate needs no network."),
        "{block}"
    );
    assert!(!block.contains("90s"), "{block}");
}
