use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

fn server(replies: Vec<(u16, Value)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/tenant/v1", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, response) in replies {
            let (mut client, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            requests.push(headers + "\r\n" + &String::from_utf8(payload).unwrap());
            let body = serde_json::to_vec(&response).unwrap();
            write!(client, "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\nLocation: /elsewhere\r\n\r\n", body.len()).unwrap();
            client.write_all(&body).unwrap();
        }
        requests
    });
    (url, thread)
}

#[test]
fn credential_and_transport_rules_do_not_depend_on_provider_name() {
    for url in [
        "http://other.example/v1",
        "https://u:password@other.example/v1",
        "https://example.com/v1?key=secret",
        "https://example.com/v1#secret",
        "https://localhost\\@unexpected.example/v1",
    ] {
        assert!(Service::new("compatible", url, "a", String::new()).is_err());
    }
    for provider in ["ollama", "lmstudio"] {
        assert!(Service::new(provider, "https://example.com/v1", "m", String::new()).is_err());
        for host in ["127.0.0.1", "[::1]", "localhost"] {
            let base = format!("http://{host}:9200/custom/v1");
            let service = Service::new(provider, &base, "m", String::new()).unwrap();
            assert_eq!(service.completion, format!("{base}/chat/completions"));
        }
    }
    for status in [301, 307, 401, 429] {
        let (url, requests) = server(vec![(status, json!({"error":"server echoed supersecret"}))]);
        let service = Service::new("compatible", &url, "m", "supersecret".to_owned()).unwrap();
        let error = service.list().unwrap_err().to_string();
        assert!(error.contains(&format!("HTTP {status}")) && !error.contains("supersecret"));
        assert_eq!(requests.join().unwrap().len(), 1);
    }
}

#[test]
fn native_protocols_read_only_answer_blocks_and_emit_expected_credential() {
    let answer = r#"{"labels":[{"id":3,"label":"B"},{"id":4,"label":"A"}]}"#;
    let sentences = [
        Utterance {
            id: 3,
            text: "原因".into(),
        },
        Utterance {
            id: 4,
            text: "结论".into(),
        },
    ];
    let chat = json!({"choices":[{"message":{"content":answer,"reasoning_content":"ignore"}}]});
    for (provider, response, suffix, header, field) in [
        (
            "deepseek",
            chat.clone(),
            "/chat/completions",
            "authorization: Bearer check-token",
            "messages",
        ),
        (
            "glm",
            chat.clone(),
            "/chat/completions",
            "authorization: Bearer check-token",
            "messages",
        ),
        (
            "responses",
            json!({"output":[{"type":"reasoning","summary":[]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]}]}),
            "/responses",
            "authorization: Bearer check-token",
            "input",
        ),
        (
            "claude",
            json!({"content":[{"type":"thinking","thinking":"ignore"},{"type":"text","text":answer}]}),
            "/messages",
            "x-api-key: check-token",
            "messages",
        ),
        (
            "gemini",
            json!({"candidates":[{"content":{"parts":[{"text":"ignore","thought":true},{"text":answer}]}}]}),
            "/models/lab%2Fdemo:generateContent",
            "x-goog-api-key: check-token",
            "contents",
        ),
    ] {
        let (base, requests) = server(vec![(200, response)]);
        let svc = Service::new(provider, &base, "lab/demo", "check-token".into()).unwrap();
        let result = rank_batches(&svc, "lab/demo", &sentences).unwrap();
        assert_eq!(result.ranked_ids, [4, 3], "{provider}");
        let requests = requests.join().unwrap();
        let (headers, body) = requests[0].split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with(&format!("POST /tenant/v1{suffix} HTTP/1.1")));
        assert!(headers.to_lowercase().contains(&header.to_lowercase()));
        assert!(!body.contains("check-token"));
        let payload: Value = serde_json::from_str(body).unwrap();
        assert!(payload.get(field).is_some());
        if provider == "responses" {
            assert_eq!(payload["store"], false);
        }
    }
}

#[test]
fn invalid_or_foreign_labels_do_not_create_a_candidate() {
    let batch = [
        Utterance {
            id: 0,
            text: "one".into(),
        },
        Utterance {
            id: 1,
            text: "two".into(),
        },
    ];
    for labels in [
        json!([{"id":0,"label":"A"},{"id":0,"label":"C"}]),
        json!([{"id":0,"label":"A"},{"id":900,"label":"D"}]),
        json!([{"id":0,"label":"A"}]),
        json!([{"id":0,"label":"X"},{"id":1,"label":"D"}]),
    ] {
        assert!(parse_labels(&json!({"labels":labels}).to_string(), &batch).is_err());
    }
}

#[test]
fn ollama_constrains_the_answer_to_one_grade_per_sentence() {
    let batch = [
        Utterance {
            id: 2,
            text: "第一句".into(),
        },
        Utterance {
            id: 3,
            text: "第二句".into(),
        },
    ];
    let (base, requests) = server(vec![(
        200,
        json!({"choices":[{"message":{"content":"{\"2\":\"C\",\"3\":\"A\"}"}}]}),
    )]);
    let service = Service::new("ollama", &base, "test", String::new()).unwrap();
    assert_eq!(
        rank_batches(&service, "test", &batch).unwrap().ranked_ids,
        [3, 2]
    );
    let requests = requests.join().unwrap();
    let body: Value = serde_json::from_str(requests[0].split_once("\r\n\r\n").unwrap().1).unwrap();
    let schema = &body["response_format"]["json_schema"]["schema"];
    assert_eq!(schema["required"], json!(["2", "3"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["2"]["enum"],
        json!(["A", "B", "C", "D"])
    );
    assert!(body["max_tokens"].as_u64().unwrap() <= 64);
    assert!(parse_ollama_labels(r#"{"3":"A","7":"C"}"#, &batch).is_err());
    assert!(parse_ollama_labels(r#"{"2":"C","3":"A","3":"D"}"#, &batch).is_err());
}

#[test]
fn list_paginates_and_omits_non_generative_gemini_models() {
    let (base, requests) = server(vec![
        (
            200,
            json!({"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]},
            {"name":"models/chat","supportedGenerationMethods":["generateContent"]}],"nextPageToken":"p/a+"}),
        ),
        (
            200,
            json!({"models":[{"name":"models/chat"},{"name":"models/fast"}]}),
        ),
    ]);
    let service = Service::new(
        "gemini",
        &format!("{base}/models/{{model}}:generateContent"),
        "",
        String::new(),
    )
    .unwrap();
    assert_eq!(service.list().unwrap(), ["chat", "fast"]);
    assert!(requests.join().unwrap()[1].starts_with("GET /tenant/v1/models?pageToken=p%2Fa%2B "));
    let (base, requests) = server(vec![(200, json!({"data":null}))]);
    assert!(
        Service::new("ollama", &base, "", String::new())
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
    requests.join().unwrap();
}
