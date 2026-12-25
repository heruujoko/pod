use crate::support::{app, within, NoUpstream, Running};
use tokio_stream::StreamExt;
use tonic_reflection::pb::v1::{
    server_reflection_client::ServerReflectionClient, server_reflection_request::MessageRequest,
    server_reflection_response::MessageResponse, ServerReflectionRequest,
};

#[tokio::test]
async fn reflection_describes_the_served_contracts() {
    let server = Running::start(app(NoUpstream)).await;
    let ask = |request| {
        let mut client = ServerReflectionClient::new(server.channel());
        async move {
            let request = ServerReflectionRequest {
                host: String::new(),
                message_request: Some(request),
            };
            let mut answers = client
                .server_reflection_info(tokio_stream::once(request))
                .await
                .unwrap()
                .into_inner();
            let answer = within("a reflection answer", answers.next()).await;
            answer.unwrap().unwrap().message_response.unwrap()
        }
    };

    let MessageResponse::ListServicesResponse(list) =
        ask(MessageRequest::ListServices(String::new())).await
    else {
        panic!("expected a list of services");
    };
    let mut services: Vec<_> = list.service.into_iter().map(|s| s.name).collect();
    services.sort();
    // The upstream's contract is known to the service, but it is not served here.
    assert_eq!(
        services,
        [
            "grpc.health.v1.Health",
            "grpc.reflection.v1.ServerReflection",
            "pod.api.echo.v1.EchoService",
        ]
    );
    for request in services
        .into_iter()
        .map(MessageRequest::FileContainingSymbol)
        .chain([MessageRequest::FileByFilename(
            "google/api/annotations.proto".into(),
        )])
    {
        let answer = ask(request).await;
        assert!(matches!(answer, MessageResponse::FileDescriptorResponse(_)));
    }
}
