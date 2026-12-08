use super::*;

#[test]
fn mention_at_finds_the_token_under_the_cursor() {
    let text = "see @src/ma";
    let query = mention_at(text, text.chars().count()).unwrap();
    assert_eq!(query.target, "src/ma");
    assert_eq!(query.start, 4);
    assert!(!query.quoted);

    let quoted = "see @\"notes fi";
    let query = mention_at(quoted, quoted.chars().count()).unwrap();
    assert_eq!(query.target, "notes fi");
    assert!(query.quoted);
}


#[test]
fn mention_at_ignores_prose_and_emails() {
    assert!(mention_at("no mention here", 15).is_none());
    assert!(mention_at("mail dev@example.com", 20).is_none());
    // A space ends the token, so the cursor is no longer in a mention.
    assert!(mention_at("@src then more", 14).is_none());
    // A bare `@` is the start of a mention with an empty fragment.
    let query = mention_at("@", 1).unwrap();
    assert_eq!(query.target, "");
}


#[test]
fn is_mention_start_matches_the_tokenizer() {
    assert!(is_mention_start("@a", 0));
    assert!(is_mention_start("hi @a", 3));
    assert!(!is_mention_start("dev@x", 3));
}

// --------------------------------------------------------------- suggestion


