use super::*;

#[test]
fn memory_search_is_literal_for_code_queries() {
    let dir = project();
    let memory = store_for(&dir);
    memory
        .add(
            "project",
            "gotcha",
            "str_replace needs an exact match",
            "",
            None,
        )
        .unwrap();
    // A code query would be an FTS5 syntax error; the file search must not care.
    let hits = memory.search("str_replace - exact", 5);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(memory.search("---", 5), Vec::new());
}

#[test]
fn search_ranks_and_limits() {
    let dir = project();
    let memory = store_for(&dir);
    memory
        .add("project", "fact", "alpha beta gamma", "", None)
        .unwrap();
    memory
        .add("project", "fact", "alpha only", "", None)
        .unwrap();
    let hits = memory.search("alpha beta gamma", 5);
    assert_eq!(hits[0].memory.body, "alpha beta gamma", "{hits:?}");
    assert_eq!(memory.search("alpha", 1).len(), 1);
}
