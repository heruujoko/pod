---
name: repo-architecture
description: Explains the layers, the request path, and how health works, with recipes for adding an incoming RPC and an outgoing dependency. Use when deciding where code belongs, adding an endpoint, calling another service, or when tests/dependency_rules.rs fails.
---

# Repository architecture

[AGENTS.md](../../../AGENTS.md) has the map of the repository and the table of where new code goes.
This skill explains how the parts work together and gives two recipes:

- [Add an incoming RPC](#recipe-add-an-incoming-rpc)
- [Add an outgoing dependency](#recipe-add-an-outgoing-dependency)

To store data in PostgreSQL, see [proto-and-attach](../proto-and-attach/SKILL.md).

## The path of a request

Paths are below `crates/service/src/`.

1. `transport/` accepts the request on the HTTP or gRPC port. A layer from `pod-core` reads the
   metadata headers into a `RequestMeta`, opens a log span, and returns `x-request-id` with the
   response.
2. `generated/api/` decodes the request and calls the controller. Both transports call the same
   method.
3. `controllers/` turns the Protobuf request into domain types, which rejects invalid input, and
   calls the service.
4. `service/` applies the business rules. It reaches other systems only through traits, called
   ports, that are declared in `domain/`.
5. `externals/` and `persistence/` implement the ports. Pass `&RequestMeta` to every external call:
   the generated clients forward the request ID, trace, baggage, and any actor your code sets.
   See [caller identity](../../../AGENTS.md#caller-identity).

`lib.rs` connects the parts: `app` creates the real dependencies, and `app_with` builds the service
from whatever it is given, so that tests can pass fakes.

Every layer returns `pod_core::Result`. `AppError` decides the HTTP status and the gRPC code, and logs
its source without sending it to the caller. The messages of `Internal`, `UpstreamUnavailable`, and
`Timeout` are fixed; the message of any other kind is sent to the caller, so never put a secret in it.
See [upstream errors](../../../AGENTS.md#upstream-errors).

`REQUEST_TIMEOUT_MS` (default 30000) limits the time until a response starts, including reading an HTTP
body. Over gRPC a shorter deadline of the caller wins. A stream that has started is not cut off. A panic
in a handler gives the caller a generic internal error; the log has its location, but not its text.

## Health

- `GET /healthz` only says that the process answers.
- `GET /readyz` and gRPC health (`grpc.health.v1.Health`) say whether this instance should receive
  requests. They include attached databases, and fail during shutdown.
- They ignore upstreams on purpose. Otherwise the outage of one upstream would also take this service
  out of rotation, including the requests that do not need the upstream.
- `/readyz` runs the checks on each request. gRPC health is updated every 2 seconds, and immediately
  when a stop signal arrives.
- On a stop signal, readiness fails immediately. The service keeps accepting requests for
  `SHUTDOWN_DELAY_MS` (default 2000), then stops accepting and drains requests for up to 6 seconds.
  A second stop signal skips the remaining delay. Set the platform stop timeout longer than the delay
  plus the drain. With Kubernetes' default `terminationGracePeriodSeconds` of 30, a delay of about
  5 to 10 seconds is reasonable; no preStop sleep is needed.
- PostgreSQL is required at startup, because migrations run then: the process exits if it cannot
  connect. Redis is not: the process starts, and is not ready until Redis answers.

## Recipe: add an incoming RPC

The example adds `Greet`. To add an RPC to an existing contract instead, add it to that `.proto` file,
run step 2, and extend the existing controller and service; there is nothing to do in step 5.

1. Create `proto/api/greeting.proto`. Use one package per file. The supported annotations are listed in
   [proto-and-attach](../proto-and-attach/SKILL.md#supported-http-annotations).

   ```proto
   syntax = "proto3";
   package pod.api.greeting.v1;

   import "google/api/annotations.proto";

   service GreetingService {
     rpc Greet(GreetRequest) returns (GreetResponse) {
       option (google.api.http) = {
         post: "/v1/greetings"
         body: "*"
       };
     }
   }

   message GreetRequest {
     string name = 1;
   }

   message GreetResponse {
     string text = 1;
   }
   ```

2. Generate the code. This writes `crates/service/src/generated/api/greeting.rs`, which contains the
   trait `GreetingServiceController`.

   ```bash
   cargo run -p pod-cli -- proto gen
   ```

3. Add `pub mod greeting;` to `mod.rs` in each of `crates/service/src/domain/`,
   `crates/service/src/service/`, and `crates/service/src/controllers/`.

4. Create the three modules.

   `crates/service/src/domain/greeting.rs` holds the types, which cannot be created with invalid
   contents:

   ```rust
   use pod_core::{AppError, Result};

   /// The name of a person, which is never empty.
   #[derive(Clone, Debug, PartialEq, Eq)]
   pub struct Name(String);

   impl Name {
       pub fn new(text: impl Into<String>) -> Result<Self> {
           let text = text.into();
           if text.is_empty() {
               return Err(AppError::invalid_argument("name must not be empty")
                   .with_detail("name", "must not be empty"));
           }
           Ok(Self(text))
       }

       pub fn as_str(&self) -> &str {
           &self.0
       }
   }
   ```

   `crates/service/src/service/greeting.rs` holds the business rule:

   ```rust
   use crate::domain::greeting::Name;

   pub struct GreetingService;

   impl GreetingService {
       pub fn greet(&self, name: &Name) -> String {
           format!("Hello, {}!", name.as_str())
       }
   }

   #[cfg(test)]
   mod tests {
       use super::*;

       #[test]
       fn greets_by_name() {
           let name = Name::new("Ada").unwrap();
           assert_eq!(GreetingService.greet(&name), "Hello, Ada!");
       }
   }
   ```

   `crates/service/src/controllers/greeting.rs` implements the generated trait:

   ```rust
   use crate::{
       domain::greeting::Name,
       generated::api::greeting::{GreetRequest, GreetResponse, GreetingServiceController},
       service::greeting::GreetingService,
   };
   use pod_core::{RequestMeta, Result};

   pub struct GreetingController {
       service: GreetingService,
   }

   impl GreetingController {
       pub fn new(service: GreetingService) -> Self {
           Self { service }
       }
   }

   #[async_trait::async_trait]
   impl GreetingServiceController for GreetingController {
       async fn greet(&self, _meta: RequestMeta, req: GreetRequest) -> Result<GreetResponse> {
           let name = Name::new(req.name)?;
           let text = self.service.greet(&name);
           Ok(GreetResponse { text })
       }
   }
   ```

5. Serve it. In `crates/service/src/lib.rs`, import `controllers::greeting::GreetingController`,
   `generated::api::greeting::{GreetingServiceGrpcServer, GreetingServiceHttpRouter}`, and
   `service::greeting::GreetingService`. Then change `app_with`:

   ```rust
       let echo = Arc::new(EchoController::new(EchoService::new(upstream)));
       let greeting = Arc::new(GreetingController::new(GreetingService));
       App::builder(service_name)
           .http(EchoServiceHttpRouter::router(echo.clone()))
           .grpc(EchoServiceGrpcServer::new(echo).into_service())
           .http(GreetingServiceHttpRouter::router(greeting.clone()))
           .grpc(GreetingServiceGrpcServer::new(greeting).into_service())
           .health_checks(checks)
           .build()
   ```

6. Test both transports. Add `mod greeting;` to `crates/service/tests/service/main.rs` and create
   `crates/service/tests/service/greeting.rs`:

   ```rust
   use crate::support::{app, NoUpstream, Running};
   use serde_json::{json, Value};
   use service::generated::api::greeting::{
       greeting_service_client::GreetingServiceClient, GreetRequest,
   };

   #[tokio::test]
   async fn greets_over_both_transports() {
       let server = Running::start(app(NoUpstream)).await;
       let response = reqwest::Client::new()
           .post(format!("{}/v1/greetings", server.http))
           .json(&json!({ "name": "Ada" }))
           .send()
           .await
           .unwrap();
       assert_eq!(response.status(), 200);
       let body: Value = response.json().await.unwrap();
       assert_eq!(body, json!({ "text": "Hello, Ada!" }));

       let mut client = GreetingServiceClient::new(server.channel());
       let request = GreetRequest { name: "Ada".into() };
       let response = client.greet(request).await.unwrap();
       assert_eq!(response.into_inner().text, "Hello, Ada!");
   }
   ```

   The test `reflection_describes_the_served_contracts` in `crates/service/tests/service/parity.rs`
   lists every gRPC service in alphabetical order. Add `"pod.api.greeting.v1.GreetingService",` to it.

7. Run `cargo fmt --all`, then `scripts/check.sh`. To call the RPC on a running service, see
   [local-e2e-verification](../local-e2e-verification/SKILL.md#run-the-service).

## Recipe: add an outgoing dependency

The example continues the previous recipe: a profile service knows the nicknames of people, and
`Greet` uses them.

1. Create `proto/external/profile.proto` with the RPCs that you call. Every one needs an HTTP
   annotation, because the generated client supports both transports. For a real service, copy its
   package, names, and field numbers exactly.

   ```proto
   syntax = "proto3";
   package pod.external.profile.v1;

   import "google/api/annotations.proto";

   service ProfileService {
     rpc GetNickname(GetNicknameRequest) returns (GetNicknameResponse) {
       option (google.api.http) = {
         get: "/v1/profiles/{name}/nickname"
       };
     }
   }

   message GetNicknameRequest {
     string name = 1;
   }

   message GetNicknameResponse {
     // Empty if the person has none.
     string nickname = 1;
   }
   ```

   Run `cargo run -p pod-cli -- proto gen`.

2. Declare the port at the end of `crates/service/src/domain/greeting.rs`, in domain terms, and import
   `pod_core::RequestMeta` there:

   ```rust
   /// The profile service, implemented by `externals::profile`.
   #[async_trait::async_trait]
   pub trait Profiles: Send + Sync + 'static {
       async fn nickname(&self, meta: &RequestMeta, name: &Name) -> Result<Option<String>>;
   }
   ```

3. Implement it. Add `pub mod profile;` to `crates/service/src/externals/mod.rs` and create
   `crates/service/src/externals/profile.rs`:

   ```rust
   use crate::{
       config::ExternalConfig,
       domain::greeting::{Name, Profiles},
       generated::external::profile::{
           GetNicknameRequest, ProfileServiceClient, ProfileServiceTransportClient,
       },
   };
   use pod_core::{client::ClientConfig, RequestMeta, Result};

   pub struct ProfileAdapter {
       client: ProfileServiceTransportClient,
   }

   impl ProfileAdapter {
       /// Connects on first use. Must be called within a Tokio runtime.
       pub fn new(service_name: &str, config: &ExternalConfig) -> Result<Self> {
           let client = ProfileServiceTransportClient::new(
               config.transport,
               ClientConfig {
                   endpoint: config.endpoint.clone(),
                   timeout: config.timeout,
                   service_name: service_name.into(),
               },
           )?;
           Ok(Self { client })
       }
   }

   #[async_trait::async_trait]
   impl Profiles for ProfileAdapter {
       async fn nickname(&self, meta: &RequestMeta, name: &Name) -> Result<Option<String>> {
           let request = GetNicknameRequest {
               name: name.as_str().into(),
           };
           let response = self.client.get_nickname(meta, request).await?;
           Ok(Some(response.nickname).filter(|nickname| !nickname.is_empty()))
       }
   }
   ```

4. Use the port. Replace `crates/service/src/service/greeting.rs`:

   ```rust
   use crate::domain::greeting::{Name, Profiles};
   use pod_core::{RequestMeta, Result};
   use std::sync::Arc;

   pub struct GreetingService {
       profiles: Arc<dyn Profiles>,
   }

   impl GreetingService {
       pub fn new(profiles: Arc<dyn Profiles>) -> Self {
           Self { profiles }
       }

       pub async fn greet(&self, meta: &RequestMeta, name: &Name) -> Result<String> {
           let nickname = self.profiles.nickname(meta, name).await?;
           let name = nickname.as_deref().unwrap_or(name.as_str());
           Ok(format!("Hello, {name}!"))
       }
   }

   #[cfg(test)]
   mod tests {
       use super::*;
       use pod_core::TransportKind;

       struct Nickname(Option<&'static str>);

       #[async_trait::async_trait]
       impl Profiles for Nickname {
           async fn nickname(&self, _: &RequestMeta, _: &Name) -> Result<Option<String>> {
               Ok(self.0.map(str::to_owned))
           }
       }

       #[tokio::test]
       async fn prefers_the_nickname() {
           let meta = RequestMeta::from_headers(&Default::default(), TransportKind::Http);
           let name = Name::new("Ada").unwrap();
           for (nickname, text) in [(None, "Hello, Ada!"), (Some("Countess"), "Hello, Countess!")] {
               let service = GreetingService::new(Arc::new(Nickname(nickname)));
               assert_eq!(service.greet(&meta, &name).await.unwrap(), text);
           }
       }
   }
   ```

   In the controller, rename `_meta` to `meta` and call
   `self.service.greet(&meta, &name).await?`.

5. Add the settings. In `crates/service/src/config.rs`:
   - `Config`: the field `pub profile: ExternalConfig,`
   - `Config::from_lookup`: `let profile = ExternalConfig::read(&mut reader, "PROFILE");` below the
     line for `upstream`, and `profile: profile?,` in `Some(Self { ... })`
   - `VALID` in the tests: `("EXTERNAL_PROFILE_TRANSPORT", "grpc"),` and
     `("EXTERNAL_PROFILE_ENDPOINT", "http://127.0.0.1:50052"),`

   The variables are now required, like those of the first upstream.

6. Connect it in `crates/service/src/lib.rs`:
   - import `domain::greeting::Profiles` and `externals::profile::ProfileAdapter`
   - in `app`, add `let profiles = ProfileAdapter::new(service_name, &config.profile)?;` and pass
     `Arc::new(profiles)` to `app_with` after `Arc::new(upstream)`
   - in `app_with`, add the parameter `profiles: Arc<dyn Profiles>` after `upstream`, and pass it to
     `GreetingService::new(profiles)`

   Do not add a health check for it; see [Health](#health).

7. Repair the tests, which now need a fake for the new port. Add this to
   `crates/service/tests/service/support.rs`, and import `service::domain::greeting::{Name, Profiles}`
   there:

   ```rust
   /// Knows no nicknames.
   pub struct NoProfiles;

   #[async_trait::async_trait]
   impl Profiles for NoProfiles {
       async fn nickname(&self, _: &RequestMeta, _: &Name) -> Result<Option<String>> {
           Ok(None)
       }
   }
   ```

   Pass `Arc::new(NoProfiles)` to every call of `app_with` below `crates/service/tests/`; the compiler
   lists them. `request_logs.rs` is a separate test program, so copy the fake into it.

   In `crates/service/tests/binary.rs`, the test `both_modes_serve_and_stop_on_signals` starts the real
   service. Set `EXTERNAL_PROFILE_TRANSPORT` and `EXTERNAL_PROFILE_ENDPOINT` there to the same values as
   the variables of the upstream.

8. Extend the local stack, so that the dependency exists without the real service.

   - `crates/service/src/mock_upstream.rs` answers over both transports. Import
     `generated::external::profile::{profile_service_server::{ProfileService, ProfileServiceServer},
     GetNicknameRequest, GetNicknameResponse}` and `axum::routing::get`, add these two lines to `app`
     before `.build()`, and add the code below them to the file:

     ```rust
             .http(Router::new().route("/v1/profiles/{name}/nickname", get(nickname_http)))
             .grpc(ProfileServiceServer::new(MockUpstream))
     ```

     ```rust
     fn nickname() -> GetNicknameResponse {
         GetNicknameResponse {
             nickname: "Countess".into(),
         }
     }

     async fn nickname_http(request: Request) -> Response {
         record_http_operation("GET /v1/profiles/{name}/nickname");
         HttpRequest::new(request).respond(Ok(nickname()))
     }

     #[tonic::async_trait]
     impl ProfileService for MockUpstream {
         async fn get_nickname(
             &self,
             request: tonic::Request<GetNicknameRequest>,
         ) -> Result<tonic::Response<GetNicknameResponse>, tonic::Status> {
             grpc_respond(&grpc_meta(&request), Ok(nickname()))
         }
     }
     ```

   - `.agi/verification/scripts/run-local.sh`: above the comment `# pod:attach:local-env`, add

     ```bash
     export EXTERNAL_PROFILE_TRANSPORT="$EXTERNAL_UPSTREAM_TRANSPORT"
     export EXTERNAL_PROFILE_ENDPOINT="$EXTERNAL_UPSTREAM_ENDPOINT"
     ```

     Always assign the endpoint like this, so that a value from your shell cannot be used.

   - `.agi/verification/scripts/test-run-local.sh`: a bad `UPSTREAM_GRPC_PORT` now affects two variables,
     and the test expects their names in alphabetical order. Change its line to

     ```bash
     refuses UPSTREAM_GRPC_PORT=1@evil.com "EXTERNAL_PROFILE_ENDPOINT, EXTERNAL_UPSTREAM_ENDPOINT"
     ```

   - `.agi/verification/docker-compose.yml`: above the comment `# pod:attach:compose-env`, add

     ```yaml
           EXTERNAL_PROFILE_TRANSPORT: ${UPSTREAM_TRANSPORT:-grpc}
           EXTERNAL_PROFILE_ENDPOINT: http://mock-upstream:${UPSTREAM_CONTAINER_PORT:-50051}
     ```

9. Run `cargo fmt --all`, `scripts/check.sh`, and `.agi/verification/scripts/verify-e2e.sh`.
