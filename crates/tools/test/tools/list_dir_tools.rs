use super::*;

#[test]
fn list_dir_is_sorted_by_recursive_traversal_and_only_marks_real_truncation() {
    let root = temp_dir("list-dir");
    fs::write(root.join("b"), "b").expect("write b");
    fs::write(root.join("a"), "a").expect("write a");
    fs::create_dir(root.join("c")).expect("create c");
    fs::write(root.join("c").join("nested"), "x").expect("write nested");

    let exact =
        list_dir(root.to_str().expect("utf-8 path"), false, 8, false, 3).expect("list exact cap");
    assert!(
        exact.find("a").unwrap() < exact.find("b").unwrap(),
        "{exact}"
    );
    assert!(exact.contains("d  c/"), "{exact}");
    assert!(!exact.contains("more entries"), "{exact}");

    let truncated = list_dir(root.to_str().expect("utf-8 path"), false, 8, false, 2)
        .expect("list with truncation");
    assert!(truncated.contains("more entries exist"), "{truncated}");
}
