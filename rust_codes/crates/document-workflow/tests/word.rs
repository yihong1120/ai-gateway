use document_workflow::{ocr::ReadSettings, word::render};
use std::{
    io::{Cursor, Read},
    path::Path,
};

#[tokio::test]
async fn native_word_preserves_sections_positioned_editable_text_and_png_backgrounds() {
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/native.pdf");
    let bytes = render(&input, &ReadSettings::default(), false)
        .await
        .unwrap();
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut xml = String::new();
    zip.by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut xml)
        .unwrap();
    let doc = roxmltree::Document::parse(&xml).unwrap();
    for (name, count) in [("sectPr", 2), ("anchor", 2), ("framePr", 2)] {
        assert_eq!(
            doc.descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == name)
                .count(),
            count
        )
    }
    assert!(
        xml.contains("Sample native page 1")
            && xml.contains("Sample native page 2")
            && xml.contains("DFKai-SB")
    );
    for i in [1, 2] {
        let mut magic = [0; 8];
        zip.by_name(&format!("word/media/page{i}.png"))
            .unwrap()
            .read_exact(&mut magic)
            .unwrap();
        assert_eq!(magic, *b"\x89PNG\r\n\x1a\n");
    }
}
