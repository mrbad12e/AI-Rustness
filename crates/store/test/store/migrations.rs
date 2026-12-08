use super::*;

#[test]
fn migrations_apply_once_and_survive_reopen() {
	let tmp = TempDir::new("migrate");
	{
		let store = Store::open(tmp.db()).unwrap();
		let version: i64 = store
			.conn
			.pragma_query_value(None, "user_version", |row| row.get(0))
			.unwrap();
		assert_eq!(version, 10);
	}
	{
		let store = Store::open(tmp.db()).unwrap();
		let version: i64 = store
			.conn
			.pragma_query_value(None, "user_version", |row| row.get(0))
			.unwrap();
		assert_eq!(version, 10);
	}
}


