use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use document_workflow::ocr::{ReadSettings, layout_source, native_source, read_document};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;

fn page(text: &str, index: usize) -> Value {
    json!({"prunedResult": {"page_index":index, "width": 200, "height": 300, "parsing_res_list":[
        {"block_content":"ignore block without bbox"},
        {"block_content":text, "block_polygon_points":[[2,2],[8,2],[8,7],[2,7]]}
    ]}})
}

#[test]
fn tags_source_including_literal_marker_text_and_blank_pages() {
    let tagged = native_source("A\n</page>\n\x0c\x0cB\x0c", None).unwrap();
    assert_eq!(
        tagged.text,
        "<page index=\"1\">\nA\n</page>\n</page>\n\n<page index=\"2\">\n\n</page>\n\n<page index=\"3\">\nB\n</page>"
    );
    assert_eq!(tagged.structural_lines, [1, 4, 6, 8, 10, 12]);
    let response = json!({"errorCode":0,"result":{"layoutParsingResults":[page("ABC\n123\n工程\n文件\n\nXYZ",0)]}});
    let result = layout_source(&response, 1, None).unwrap();
    assert_eq!(
        result.text,
        "<page index=\"1\">\n<ocr-block>\nABC 123工程文件\n\nXYZ\n</ocr-block>\n</page>"
    );
    assert_eq!(result.structural_lines, [1, 2, 6, 7]);
    assert!(layout_source(&response, 2, None).is_err());
    assert!(layout_source(&response, 1, Some(3)).is_err());
    let bad = json!({"errorCode":0,"result":{"layoutParsingResults":[page("wrong page",1)]}});
    assert!(layout_source(&bad, 1, None).is_err());
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[tokio::test]
async fn native_ignores_unused_raster_resource_and_keeps_all_pages() {
    let source = read_document(&fixture("native.pdf"), &ReadSettings::default())
        .await
        .unwrap();
    assert_eq!(source.kind, "native_pdf_text");
    assert_eq!(source.structural_lines, [1, 3, 5, 7]);
    assert!(source.text.contains("Sample native page 1"));
    assert!(source.text.contains("Sample native page 2"));
}

#[tokio::test]
async fn displayed_raster_routes_whole_document_through_sequential_ocr_chunks() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let settings = ReadSettings {
        paddle_url: format!("http://{}", listener.local_addr().unwrap()),
        ocr_chunk_pages: 3,
        ..ReadSettings::default()
    };
    let stub = thread::spawn(move || {
        let mut first = 0;
        for count in [3, 1] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            let (end, length) = loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                if let Some(i) = request.windows(4).position(|s| s == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..i]).to_lowercase();
                    assert!(headers.starts_with("post /layout-parsing http/1.1"));
                    let length: usize = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ")?.parse().ok())
                        .unwrap();
                    break (i + 4, length);
                }
            };
            while request.len() < end + length {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
            }
            let body: Value = serde_json::from_slice(&request[end..end + length]).unwrap();
            assert_eq!(body["fileType"], 0);
            assert_eq!(body["useLayoutDetection"], true);
            assert_eq!(body["restructurePages"], false);
            assert_eq!(body["visualize"], false);
            let pdf = STANDARD.decode(body["file"].as_str().unwrap()).unwrap();
            assert!(pdf.starts_with(b"%PDF-"));
            let items = (0..count)
                .map(|i| page(&format!("識別頁面{}", first + i + 1), i))
                .collect::<Vec<_>>();
            let response =
                json!({"errorCode":0,"result":{"layoutParsingResults":items}}).to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            first += count;
        }
    });
    let source = read_document(&fixture("mixed.pdf"), &settings)
        .await
        .unwrap();
    stub.join().unwrap();
    assert_eq!(source.kind, "paddle_layout_ocr");
    assert_eq!(source.text.matches("<page index=").count(), 4);
    assert!(source.text.contains("識別頁面4"));
    assert!(!source.text.contains("Sample native"));
}
