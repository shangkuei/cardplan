//! The web harness: an Access verifier that trusts one test signing key, tokens signed
//! with it (or with another key), and the API and web routes served together.
#![allow(dead_code)]

use super::{Server, seeded};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use cardplan_server::api;
use cardplan_server::app::plugins;
use cardplan_server::app::secret::Secret;
use cardplan_server::app::write::App;
use cardplan_server::store::Reads;
use cardplan_server::web::{self, Access};
use http_body_util::BodyExt;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;

pub const TEAM: &str = "demo-team";
pub const AUD: &str = "0123456789abcdef";
pub const OWNER_EMAIL: &str = "owner@example.com";
pub const KID: &str = "test-key";

/// The test signing key (RSA 2048, generated for these tests only).
pub const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDHkBAAZW1fNkKz
bfU0YdPqqTu7Lsh0JPzNq3xNpVTcr5njDbVlNaDKwEOKI+5y5+v1/AskiTwc+CaA
REQT/PMyhDI8ul4yCykzCaSiqLPA7ft1jEcUg2wSjJtrl/drsXqJhl7g/wuDpzaZ
ZXEIOYYBDMjHXVoCMOmZhfnb2KWxomRFZj/X9nUwYtuxICgKlTWN/NXbigBKZNjD
nRbadq+Ry9tKK7yDXv8/22RMeNKlhp9VIx18B3GAoNoI2BlPwD+b8bnuVbuYj9pJ
DQ/s7Z4ogrLyf4QBmAi5YTEccha0bYOJ91W0ExqInTDk5Ug+TZS1z9ldarPKqqHp
lllBcnj9AgMBAAECggEAKqPCd4M0elqKp/H/qYCZmhMs2xLk68QXbA6PEbwYxMqU
c+oy7vwlbgzkoXiJ821Qgo+nBdh4yqvO9isf7LFoeUu7vDQJ+mFeHTSbQ9IODlQL
HZOqgFyQU+pNLxEaYZ1bVFUsoqB8IlYxGVeObjZ0Rncn00lD+SHgV9hDidDhnnF2
pf1qzg/9FDltl8vxD0gNS2m8dpdU+jgM7ty0lIGz0JjZwUTJ3LwxanbBIWPnpEbM
8J0T9hSyGC0ts67SS3skcqqJFeVsGAhQNYe+dVGMT0hl/byLXgAH9x7I4sr7X8S6
UBqiZhDOEbu6DzzLjrgoiaoRVVu1Mm/Uj4yAJfBnAQKBgQDmS/jA3F27RxIqmvr1
VEIJHA7pDNks1rxmzZGvj+cjEMpo0+ZAsmW4Uhnvzpp5gMJgpA0O2jOEVpav3IPg
f68u7u78Z+nrXg0XYFS0mbyXmoUUdDnw8zpdwZbhDuDZbGbftL2biJAcaPiT47bo
3w4VbGLeUYyiKHMVCLf2boJ/PQKBgQDd1fW3qnc7O6D9HcusvTcQX70KsTAJ4old
AwNQmYPATx7pMzjd6Cdvk1ABcRIVykgpkZYXpGTAaafGOqcAlzh2tcSa5Dc8MUoQ
qhZqsuWHUQIJzg/g/+8sXRzRfu9n5pmyf3weFeFvGGONWyYFgfO7lVtyzXiO5dvw
tVavkBt8wQKBgH+vP4wuogljrj7RDrNWtAY4+EteREsIBA07jLq6HnziolbcpZzZ
TGyVmKvM8PjM2viZ/GNvt4B4QbPfn36pTIfJEdgABUHqM3fygQRg+J9VnNNqXXWq
ZYH2A6FkjmX+JEuD+lxxqvUVfj0A1Djo8vYN0gNRU5fUtXnEC7smKlRBAoGBAIAs
/1QHJ+tOsd9ult+RWL6aQtVpudMMVMgsVH7+pJS6Yqbl1MbLO/YJDSI4HfX/MiDq
oOm6MAjJQ4qTGymJNrPIpPfGQ3ABHsVwMZGnGl5MXTwjFyOvXZepmVwm1teW81mi
tamAhQg29FaZwudNxfGuA+/abv1KLQHxFUxNnMRBAoGAfOFOy4BscVxUCZtBi1Dr
7N4Wf7E+LezhAymhYiQb8C4OWIEof0UApgOuRqNx+O0Ch5iaMX59OnaEsibbzige
V/BIHUlvO7At79bbt25TNreallk2OlfU4QSINa06OqeMze690rgDxMW0Kw7lj0p4
mdHMAjwOrhKm6lx/QBiotec=
-----END PRIVATE KEY-----";

/// The public half of [`TEST_KEY`].
pub const TEST_PUBLIC: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAx5AQAGVtXzZCs231NGHT
6qk7uy7IdCT8zat8TaVU3K+Z4w21ZTWgysBDiiPucufr9fwLJIk8HPgmgEREE/zz
MoQyPLpeMgspMwmkoqizwO37dYxHFINsEoyba5f3a7F6iYZe4P8Lg6c2mWVxCDmG
AQzIx11aAjDpmYX529ilsaJkRWY/1/Z1MGLbsSAoCpU1jfzV24oASmTYw50W2nav
kcvbSiu8g17/P9tkTHjSpYafVSMdfAdxgKDaCNgZT8A/m/G57lW7mI/aSQ0P7O2e
KIKy8n+EAZgIuWExHHIWtG2DifdVtBMaiJ0w5OVIPk2Utc/ZXWqzyqqh6ZZZQXJ4
/QIDAQAB
-----END PUBLIC KEY-----";

/// Another key the verifier does not trust.
pub const OTHER_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQDOJ4ZPkldR7FD4
mBv3szYXqtRxzcLZ4UH3ZXXIWfRDg5Zk2nDd/7joAjdnKy00/fOIfyujrtn431Tm
A0QyrjIhVK/KqCI3GsdErUhGGp4rCwZkSMB4F6iuwWFoGx1+q0l1vE6vl7Thhgn3
x+PgLJqgg5y/Kt163ATkV6jXJZy+V265MJ8QBEstfKxVLXBkUD1gnyK3hz1Vemzh
TJPDqqdRfsOMlAm4+f3auyNIt0ZQqH6sAEIVNTy554/gKWXwMXHWuoIeQGIp+oSo
EXKZIzUXIRDAZyRT8fTyZ0FDglCL9B7QLWguMbluGL8peB+rtFt0S/oIdUJyjpSx
X1rjqmA3AgMBAAECggEAC9I8Y2ey1iHE6txeDjAak/TZxcTUvYWrMLKCtIBj/1MW
VqYn/rLhOXyXDLVvHDDLvDH+oJ4wJZM43Q+m43kVqs+eXPKTM7G3Z3rAQDTaiQFS
1oFNeBVzOMIiAcQ8Rr0vsy6fHHaIir4S6EBwErS8ESQ64sNke90N8sIMDno7qLZk
aC1TDVzBuuXpZSG9UfX6g1MtW60EvzAZJC3f5I/or0X3ESGy9MNUZCONe5T1bbkY
9wPOjLvwErkNR54+2AaStwfDKowPtIoRra77pruDspzoq9NQkbzH+uqs3rivvNaZ
LQC5zcadeeYWePiYRBZg+rQbtKRxzrik0UMSrYRywQKBgQDt45cswfPKoiaJCIUf
Et9/dwO5mfKdzrOAlIR+EyFaPAtt5luEDeRhEg7qAEBVvXQgDXnUAiRzq/eedjpf
KqBxK9wFR+IIv7a2++mWb9pvGKS2poaf0WQY9K/bl/O6NjzBDDeXb51MxkzsBjQ/
rbkzFUK8OA04gtsHFJMKaY8f8QKBgQDd2W64A7Bgah4fRv6HSmdPDvVrpWOMB5rk
7IZpLTY+j8CPnS01QO6Rgw57AtCEwrepIuaCvxtbeGcE2dI/biNpvNITgC33R4nR
O008XjQJBE2IgoMqHAH1FI9+GUM2uY8seQiP29fqX1hEAsREfiQ69nbAsTJUG/MS
3T+Ua/8qpwKBgEQH0BXWqZeLY6XQr/FA/nV/XatYYU/L6v2ce39qjSE3BrW5KPbM
2kEAXw+AXuWmNm1sLSj6K96AkWHZwbuxfwyeVF+WPQfve5s804JYHomi7Ifne5x8
zzlr0FbmT6czF5DFo6hFHSD1nM3qwEptrgbzz4/wH6fHlEekFKDnqyyhAoGAanww
YdEbetvUw4yPJZ84AUGb2WSUaKVJ2vIQ/jD+ZX8YnZaDGZmmKWAvtim+rsrL3zpq
TH2wgvJC+JgZC+swwlMovsV6ysOiyjRduUk6Ts2q7Yg/rxmsctfAnHVBxuXAbEdY
Lb0HYW8MbfCqBnpJp6efjpQ/JRIZVYevOe2wl+cCgYAwEZwk4npKyzQhMs3Y1x/D
vJNuxFT3PrXxBerInv3/9RAe4duUWUi9H0WKHDE5u1vEHnUkrVzJUq3yGL/DLGE+
kqAwgiWVVJB1/HetT/qQPNv1or/uVsMpZa5AL3QL/YVK9FBMF+1+AP0KhaO/yky7
2FA/A77fbGLT6X2ipHeOWg==
-----END PRIVATE KEY-----";

/// A verifier for [`TEAM`], [`AUD`] and [`OWNER_EMAIL`] that trusts [`TEST_PUBLIC`] as
/// key [`KID`].
pub fn access() -> Access {
    let key = DecodingKey::from_rsa_pem(TEST_PUBLIC.as_bytes()).unwrap();
    Access::new(TEAM, AUD, OWNER_EMAIL, vec![(KID.to_owned(), key)])
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The claims of a valid Access token for the owner.
pub fn claims() -> Value {
    let now = now();
    json!({
        "aud": [AUD],
        "email": OWNER_EMAIL,
        "exp": now + 300,
        "iat": now - 10,
        "nbf": now - 10,
        "iss": format!("https://{TEAM}.cloudflareaccess.com"),
        "type": "app",
        "identity_nonce": "n",
        "sub": "7335d417-61da-459d-899c-0a01c76a2f94",
        "country": "TW"
    })
}

/// `claims` signed with `key` (PEM) under RS256, with header `kid`.
pub fn sign(key: &str, kid: Option<&str>, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = kid.map(str::to_owned);
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(key.as_bytes()).unwrap(),
    )
    .unwrap()
}

/// `claims` signed with the trusted test key.
pub fn jwt(claims: &Value) -> String {
    sign(TEST_KEY, Some(KID), claims)
}

/// The seeded store of [`super::server`], served with the API and the web routes; the
/// web trusts `access`.
pub async fn web_server(access: Option<Access>) -> Server {
    let (store, owner) = seeded().await;
    let registry = plugins::registry(&store.read().await.unwrap(), vec![])
        .await
        .unwrap();
    let secret = Secret::new("s".repeat(32)).unwrap();
    let app = Arc::new(App::with_registry(store.clone(), secret, registry));
    let router = api::router(app.clone()).merge(web::router(app, access.map(Arc::new)));
    Server {
        router,
        store,
        owner,
    }
}

/// A web response: its status, content type and body.
pub struct Page {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub content_type: String,
    pub body: String,
}

/// `GET uri` with these extra headers.
pub async fn fetch(router: &Router, uri: &str, headers: &[(&str, &str)]) -> Page {
    let mut request = Request::builder().method("GET").uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Page {
        status,
        headers,
        content_type,
        body: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

/// `GET uri` as the owner, with a valid token in the Access header.
pub async fn owner_get(router: &Router, uri: &str) -> Page {
    let token = jwt(&claims());
    fetch(router, uri, &[("cf-access-jwt-assertion", &token)]).await
}
