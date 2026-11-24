use desk_client::transfer::Files;
use std::fs;

#[test]
fn transfers_unicode_file_without_overwriting_an_existing_copy() {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let payload = (0..75_000).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let source = left.join("中文.bin");
    fs::write(&source, &payload).unwrap();
    fs::write(right.join("中文.bin"), b"existing").unwrap();
    let mut sender = Files::new(left);
    let mut receiver = Files::new(right.clone());
    let mut offer = sender.offer(&source).unwrap();
    loop {
        let response = receiver.handle(offer).unwrap().unwrap();
        match sender.handle(response).unwrap() {
            Some(next) => offer = next,
            None => break,
        }
    }
    assert_eq!(fs::read(right.join("中文.bin")).unwrap(), b"existing");
    assert_eq!(fs::read(right.join("中文 (1).bin")).unwrap(), payload);
}
