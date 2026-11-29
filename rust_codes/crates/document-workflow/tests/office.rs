use std::io::Write;

#[test]
fn word_archives_require_the_document_part_and_disallow_macros() {
    let dir = tempfile::tempdir().unwrap();
    for (index, entries) in [
        ["[Content_Types].xml", "word/document.xml"],
        ["[Content_Types].xml", "orphan.xml"],
        ["word/document.xml", "word/vbaProject.bin"],
    ]
    .iter()
    .enumerate()
    {
        let path = dir.path().join(format!("{index}.docx"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for name in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"<root/>").unwrap();
        }
        zip.finish().unwrap();
        assert_eq!(
            document_workflow::office::validate(&path).is_ok(),
            index == 0
        );
    }
}

#[tokio::test]
#[ignore = "requires the eip-office Docker image installed by this repository"]
async fn real_networkless_office_converter_returns_extractable_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.doc");
    std::fs::write(&path, br"{\rtf1\ansi Sample official document.}").unwrap();
    let result = document_workflow::office::normalize(&path, Some(30 * 1024 * 1024))
        .await
        .unwrap();
    let source = document_workflow::ocr::read_document(&result.path, &Default::default())
        .await
        .unwrap();
    assert!(source.text.contains("Sample official document."));
    assert_eq!(source.kind, "native_pdf_text");
}
