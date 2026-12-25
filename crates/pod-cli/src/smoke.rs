//! `smoke`: calls a unary RPC using only its descriptor, so it works for any contract and does not
//! need the service to compile.

use crate::proto;
use anyhow::{anyhow, bail, ensure, Context, Result};
use http::uri::PathAndQuery;
use prost_reflect::{
    prost::Message, DescriptorPool, DynamicMessage, MessageDescriptor, MethodDescriptor,
    SerializeOptions,
};
use serde_json::{json, Map, Value};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tonic::{
    codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder},
    metadata::{AsciiMetadataKey, AsciiMetadataValue, MetadataMap},
    transport::Endpoint,
    Code, Request, Response, Status,
};

#[derive(clap::Args)]
pub struct Args {
    /// Address of the gRPC server, such as http://127.0.0.1:50051.
    #[arg(long)]
    endpoint: String,
    /// Full name of the method, such as pod.api.greeting.v1.GreetingService/Greet.
    #[arg(long)]
    method: String,
    /// The request message in Protobuf's JSON format.
    #[arg(long, default_value = "{}")]
    json: String,
    /// Request metadata as `name: value`. Can be repeated.
    #[arg(short = 'H', long = "header")]
    headers: Vec<String>,
    /// Limit for the whole call, including connecting.
    #[arg(long, default_value_t = 3000, value_parser = clap::value_parser!(u32).range(1..))]
    timeout_ms: u32,
}

/// Make the call and print `{"response": ..., "metadata": ...}`.
pub fn run(root: &Path, args: &Args) -> Result<()> {
    let metadata = parse_headers(&args.headers)?;
    let method = find_method(&proto::descriptors(&root.join("proto"))?, &args.method)?;
    let message = parse_message(method.input(), &args.json)?;
    let endpoint = Endpoint::from_shared(args.endpoint.clone()).context("invalid --endpoint")?;
    let timeout = Duration::from_millis(args.timeout_ms.into());

    let mut request = Request::new(message);
    *request.metadata_mut() = metadata;
    request.set_timeout(timeout);

    let started = Instant::now();
    let response = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(timeout, call(endpoint, &method, request))
                .await
                .unwrap_or_else(|_| Err(Status::cancelled("").into()))
        });
    let response = response.map_err(|error| match error.downcast_ref::<Status>() {
        // Tonic, too, reports an expired deadline as `Cancelled`.
        Some(status) if status.code() == Code::Cancelled && started.elapsed() >= timeout => {
            anyhow!("no response within {} ms", args.timeout_ms)
        }
        Some(status) => anyhow!("gRPC error {:?}: {}", status.code(), status.message()),
        None => error,
    })?;
    println!("{}", to_json(response)?);
    Ok(())
}

fn find_method(pool: &DescriptorPool, name: &str) -> Result<MethodDescriptor> {
    let (service_name, method_name) = name
        .split_once('/')
        .context("--method must have the form package.Service/Method")?;
    let service = pool.get_service_by_name(service_name).with_context(|| {
        let known: Vec<_> = pool.services().map(|s| s.full_name().to_owned()).collect();
        format!(
            "unknown service `{service_name}`; proto/ defines: {}",
            known.join(", ")
        )
    })?;
    let method = service
        .methods()
        .find(|method| method.name() == method_name)
        .with_context(|| {
            let known: Vec<_> = service.methods().map(|m| m.name().to_owned()).collect();
            format!(
                "`{service_name}` has no method `{method_name}`; it has: {}",
                known.join(", ")
            )
        })?;
    ensure!(
        !method.is_client_streaming() && !method.is_server_streaming(),
        "`{name}` is a streaming method; only unary methods are supported"
    );
    Ok(method)
}

fn parse_message(descriptor: MessageDescriptor, json: &str) -> Result<DynamicMessage> {
    let context = || format!("--json is not a valid {}", descriptor.full_name());
    let mut deserializer = serde_json::Deserializer::from_str(json);
    let message =
        DynamicMessage::deserialize(descriptor.clone(), &mut deserializer).with_context(context)?;
    deserializer.end().with_context(context)?;
    Ok(message)
}

/// Errors leave out the values, which may be credentials.
fn parse_headers(headers: &[String]) -> Result<MetadataMap> {
    let mut metadata = MetadataMap::new();
    for (index, header) in headers.iter().enumerate() {
        let (name, value) = header
            .split_once(':')
            .with_context(|| format!("header {} must have the form `name: value`", index + 1))?;
        let name = name.trim().to_ascii_lowercase();
        // Tonic sets or drops these.
        if name.starts_with("grpc-") || matches!(name.as_str(), "te" | "content-type") {
            bail!("header `{name}` is reserved by gRPC");
        }
        let key: AsciiMetadataKey = name.parse().map_err(|_| {
            anyhow!(
                "header {} has an invalid or binary (`-bin`) name",
                index + 1
            )
        })?;
        let value: AsciiMetadataValue = value
            .trim()
            .parse()
            .map_err(|_| anyhow!("header `{name}` has a value that is not printable ASCII"))?;
        metadata.append(key, value);
    }
    Ok(metadata)
}

async fn call(
    endpoint: Endpoint,
    method: &MethodDescriptor,
    request: Request<DynamicMessage>,
) -> Result<Response<DynamicMessage>> {
    let channel = endpoint.connect().await.context("cannot connect")?;
    let mut client = tonic::client::Grpc::new(channel);
    client.ready().await.context("cannot connect")?;
    let service = method.parent_service();
    let path = PathAndQuery::try_from(format!("/{}/{}", service.full_name(), method.name()))?;
    Ok(client
        .unary(request, path, DynamicCodec(method.output()))
        .await?)
}

fn to_json(response: Response<DynamicMessage>) -> Result<Value> {
    let headers = response.metadata().clone().into_headers();
    let mut metadata = Map::new();
    for name in headers.keys() {
        let values: Vec<_> = headers
            .get_all(name)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()))
            .collect();
        metadata.insert(name.to_string(), values.join(", ").into());
    }
    // Include fields with default values, so that a script can tell "empty" from "not in the contract".
    let options = SerializeOptions::new().skip_default_fields(false);
    let message = response
        .get_ref()
        .serialize_with_options(serde_json::value::Serializer, &options)?;
    Ok(json!({ "response": message, "metadata": metadata }))
}

/// Encodes any message, and decodes messages of the given type.
struct DynamicCodec(MessageDescriptor);

impl Codec for DynamicCodec {
    type Encode = DynamicMessage;
    type Decode = DynamicMessage;
    type Encoder = Self;
    type Decoder = Self;

    fn encoder(&mut self) -> Self {
        Self(self.0.clone())
    }

    fn decoder(&mut self) -> Self {
        Self(self.0.clone())
    }
}

impl Encoder for DynamicCodec {
    type Item = DynamicMessage;
    type Error = Status;

    fn encode(
        &mut self,
        message: DynamicMessage,
        buffer: &mut EncodeBuf<'_>,
    ) -> Result<(), Status> {
        message
            .encode(buffer)
            .map_err(|error| Status::internal(error.to_string()))
    }
}

impl Decoder for DynamicCodec {
    type Item = DynamicMessage;
    type Error = Status;

    fn decode(&mut self, buffer: &mut DecodeBuf<'_>) -> Result<Option<DynamicMessage>, Status> {
        DynamicMessage::decode(self.0.clone(), buffer)
            .map(Some)
            .map_err(|error| Status::internal(format!("cannot decode the response: {error}")))
    }
}
