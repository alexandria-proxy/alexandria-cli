use serde_json::{Value, json};

use super::{def, put};
use crate::sub::link::{link, norm_net};

pub(super) fn stream(ln: &link, def_sec: &str) -> Value {
    let get = |key| ln.get(key);
    let net = norm_net(def(get("type"), "tcp"));
    let sec = def(get("security"), def_sec);
    let mut ss = json!({ "network": net, "security": sec });
    match net.as_str() {
        "ws" | "httpupgrade" | "xhttp" => {
            let mut path = json!({});
            put(&mut path, "path", get("path"));
            put(&mut path, "host", get("host"));
            let key = match net.as_str() {
                "ws" => "wsSettings",
                "httpupgrade" => "httpupgradeSettings",
                _ => {
                    put(&mut path, "mode", get("mode"));
                    "xhttpSettings"
                }
            };
            ss[key] = path;
        }
        "grpc" => {
            let mut grpc = json!({ "serviceName": def(get("serviceName"), get("path")) });
            if get("mode").contains("multi") {
                grpc["multiMode"] = json!(true);
            }
            ss["grpcSettings"] = grpc;
        }
        "http" => {
            let mut http = json!({});
            put(&mut http, "path", get("path"));
            if !get("host").is_empty() {
                http["host"] = json!(csv(get("host")));
            }
            ss["httpSettings"] = http;
        }
        "kcp" => {
            let mut kcp = json!({ "header": { "type": def(get("headerType"), "none") } });
            put(&mut kcp, "seed", get("seed"));
            ss["kcpSettings"] = kcp;
        }
        "quic" => {
            ss["quicSettings"] = json!({
                "security": def(get("quicSecurity"), "none"), "key": get("key"),
                "header": { "type": def(get("headerType"), "none") }
            });
        }
        "tcp" if get("headerType") == "http" => {
            let mut req = json!({});
            if !get("host").is_empty() {
                req["headers"] = json!({ "Host": csv(get("host")) });
            }
            if !get("path").is_empty() {
                req["path"] = json!(csv(get("path")));
            }
            ss["tcpSettings"] = json!({ "header": { "type": "http", "request": req } });
        }
        _ => {}
    }
    match sec {
        "tls" => {
            let mut tls = json!({
                "serverName": def(get("sni"), def(get("host"), &ln.host))
            });
            let insecure = get("allowInsecure");
            if insecure == "1" || insecure.eq_ignore_ascii_case("true") {
                tls["allowInsecure"] = json!(true);
            }
            if !get("alpn").is_empty() {
                tls["alpn"] = json!(csv(get("alpn")));
            }
            put(&mut tls, "fingerprint", get("fp"));
            ss["tlsSettings"] = tls;
        }
        "reality" => {
            let mut r = json!({
                "serverName": get("sni"), "fingerprint": def(get("fp"), "chrome"),
                "publicKey": get("pbk"), "shortId": get("sid")
            });
            put(&mut r, "spiderX", get("spx"));
            ss["realitySettings"] = r;
        }
        _ => {}
    }
    ss
}

fn csv(txt: &str) -> Vec<&str> {
    txt.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}
