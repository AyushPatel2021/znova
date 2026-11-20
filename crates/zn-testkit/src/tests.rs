use super::sweep::{Kind, alive, classify, stale};
use super::*;

#[test]
fn prefixes() {
    for ok in ["sql", "schema", "a", "a_1", "x".repeat(MAX_PREFIX).as_str()] {
        assert!(check_prefix(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "1a",
        "_a",
        "Sql",
        "a-b",
        "a b",
        "x".repeat(MAX_PREFIX + 1).as_str(),
    ] {
        assert!(
            matches!(check_prefix(bad), Err(TestkitError::InvalidPrefix(_))),
            "{bad}"
        );
    }
}

#[test]
fn hash_is_stable_and_separates_parts() {
    assert_eq!(fnv1a(&[]), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a(&["a"]), fnv1a(&["a"]));
    assert_ne!(fnv1a(&["ab", "c"]), fnv1a(&["a", "bc"]));
    // Pinned so a change to the hash is a deliberate one.
    assert_eq!(fnv1a(&["zn"]), 0xce4a_b419_876c_d37b);
}

fn server() -> Server {
    Server {
        host: "h".into(),
        port: "1".into(),
        owner: "o".into(),
        app: "zn_app".into(),
    }
}

#[test]
fn names_and_urls() {
    let s = server();
    assert_eq!(s.url("u", "d"), "host=h port=1 user=u dbname=d");
    assert_eq!(s.maintenance(), "host=h port=1 user=o dbname=postgres");
    let longest = "x".repeat(MAX_PREFIX);
    let t = template_name(&longest, &s, "CREATE TABLE a ()").ok();
    let t = t.as_ref().map_or_default(Ident::as_str);
    assert!(t.starts_with("zn_t_xxxx") && t.len() <= 63, "{t}");
    assert_eq!(classify(t), Kind::Template);
    let other = template_name("sql", &s, "CREATE TABLE b ()").ok();
    assert_ne!(other.as_ref().map(Ident::as_str), Some(t));
    let clone = format!("zn_t_{longest}_{}_{}", u32::MAX, u64::MAX);
    assert!(Ident::new(&clone).is_ok(), "{clone}");
}

#[test]
fn classifies_names() {
    assert_eq!(classify("zn_t_sql_123_4"), Kind::Clone { pid: 123 });
    assert_eq!(classify("zn_t_a_1_123_4"), Kind::Clone { pid: 123 });
    assert_eq!(classify("zn_t_sql_tpl_0123456789abcdef"), Kind::Template);
    assert_eq!(classify("zn_t_sql_tpl_0123456789012345"), Kind::Template);
    assert_eq!(classify("zn_t_sql_tpl_0123"), Kind::Other);
    assert_eq!(classify("zn_t_123_4"), Kind::Other);
    assert_eq!(classify("zn_t_sql_x_4"), Kind::Other);
    assert_eq!(classify("zn_t_sql_99999999999_4"), Kind::Other);
    assert_eq!(classify("znova"), Kind::Other);
    assert_eq!(classify("zn_t_"), Kind::Other);
}

#[test]
fn sweep_decisions() {
    let me = std::process::id();
    assert!(alive(me));
    let dead = u32::MAX;
    assert!(!alive(dead));
    assert!(!stale(&Kind::Clone { pid: me }, None, 0, me));
    assert!(stale(&Kind::Clone { pid: dead }, None, 0, me));
    assert!(stale(&Kind::Template, None, 0, me));
    assert!(!stale(&Kind::Template, Some(100), 100, me));
    assert!(!stale(&Kind::Template, Some(100), 100 + 3 * 24 * 3600, me));
    assert!(stale(&Kind::Template, Some(100), 101 + 3 * 24 * 3600, me));
    assert!(!stale(&Kind::Template, Some(200), 100, me));
    assert!(!stale(&Kind::Other, None, 0, me));
}

#[test]
fn errors_display_their_codes() {
    assert!(
        TestkitError::InvalidPrefix("X".into())
            .to_string()
            .starts_with("ZN-T901")
    );
    let db = DbError::Connect("down".into());
    assert!(
        TestkitError::Setup(db.clone())
            .to_string()
            .starts_with("ZN-T902")
    );
    assert!(TestkitError::from(db).to_string().starts_with("ZN-S320"));
}

#[test]
fn environment_defaults() {
    let s = Server::from_env();
    if std::env::var_os("ZN_TEST_PG_PORT").is_none() {
        assert_eq!(s.port, "54318");
    }
    assert!(!s.owner.is_empty() && !s.app.is_empty());
    assert!(now() > 1_700_000_000);
}
