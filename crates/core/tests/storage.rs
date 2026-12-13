//! The library on an isolated home and data dir (one process: one home, so everything is in one test).

use ls_core::models::{Bookmark, INBOX_ID, Lesson, LessonPatch, LessonStatus, ProjectCreate, ProjectPatch};
use ls_core::settings::store;
use ls_core::storage::{LibraryDb, Lessons, Projects};
use serde_json::json;

#[test]
fn library_round_trip() {
    let root = std::env::temp_dir().join(format!("ls-storage-{}", uuid::Uuid::new_v4()));
    // SAFETY: set before anything reads the home (the only test in this binary).
    unsafe { std::env::set_var("LECTURE_STUDIO_HOME", root.join("home")) };
    store::update(|s| s.data_dir = root.join("data").to_string_lossy().into_owned()).unwrap();

    // an old-format db: lessons keyed by id, the Inbox with an old Russian default name, an unknown field
    std::fs::create_dir_all(root.join("data")).unwrap();
    ls_core::fs::write_json(
        &root.join("data/notebook_db.json"),
        &json!({"projects": [{"id": INBOX_ID, "name": "Входящие"}],
                "lessons": {"less_a": {"id": "less_a", "job_id": "a", "title": "Старый", "future_field": 7}},
                "threads": {"lesson:less_a": {"x": 1}}}),
    )
    .unwrap();
    let inbox = Projects::get(INBOX_ID).unwrap();
    assert_eq!((inbox.name.as_str(), inbox.lesson_count), ("", 1));

    let p = Projects::create(&ProjectCreate { name: "  Курс  ".into(), description: String::new() }).unwrap();
    assert_eq!(p.name, "Курс");
    Projects::patch(&p.id, &ProjectPatch { name: Some("Курс Python".into()), description: None }).unwrap();

    let patch = LessonPatch {
        project_id: Some(p.id.clone()),
        status: Some(LessonStatus::ToReview),
        bookmarks: Some(vec![
            Bookmark { id: "b2".into(), t: 30.0, label: "потом".into() },
            Bookmark { id: "b1".into(), t: 5.0, label: String::new() },
        ]),
        ..Default::default()
    };
    let l = Lessons::patch("less_a", &patch).unwrap().unwrap();
    assert_eq!(l.bookmarks[0].id, "b1"); // sorted by time
    let db = LibraryDb::read();
    assert_eq!(db["lessons"][0]["future_field"], 7); // unknown fields survive a save
    assert_eq!(Lessons::all(Some(&p.id), None, None).len(), 1);
    assert_eq!(Lessons::all(None, Some("to_review"), Some("стар")).len(), 1);
    assert_eq!(Projects::get(&p.id).unwrap().lesson_count, 1);

    Lessons::save(&Lesson { id: "less_b".into(), job_id: "b".into(), ..Default::default() }).unwrap();
    assert!(Projects::delete(&p.id).unwrap()); // its lesson goes to the Inbox
    assert_eq!(Lessons::get("less_a").unwrap().project_id, INBOX_ID);
    assert!(!Projects::delete(INBOX_ID).unwrap());
    assert!(Lessons::delete("less_a", true).unwrap());
    assert!(LibraryDb::read()["threads"].get("lesson:less_a").is_none());
    assert_eq!(Lessons::all(None, None, None).len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}
