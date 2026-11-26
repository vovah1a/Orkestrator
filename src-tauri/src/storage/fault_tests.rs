use super::{Mutation, Store};
use crate::domain::types::AppError;
use std::{fs, io::Cursor};

#[test]
fn disk_full_across_object_publication_never_creates_a_dangling_row() {
    use super::objects::Boundary;
    for boundary in [Boundary::DataSync, Boundary::DirectorySync] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let result = store
            .objects()
            .put_with(
                &mut Cursor::new(b"input"),
                || Ok(()),
                |step| {
                    if step == boundary {
                        return Err(AppError::new("disk_full", "objects", "Injected ENOSPC"));
                    }
                    Ok(())
                },
            )
            .and_then(|r| store.write(Mutation::RegisterObject(r)));
        assert!(result.is_err());
        let base = root.path().join("workspaces").join(store.generation());
        assert_eq!(
            fs::read_dir(base.join("objects")).unwrap().count(),
            usize::from(boundary == Boundary::DirectorySync)
        );
        let db = rusqlite::Connection::open(base.join("workspace.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM objects", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
