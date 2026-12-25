//! Generates controllers, bridges, routers, and clients next to Tonic's service stubs.

use super::contract::{rust_name, Binding, Body, Field, Side};
use proc_macro2::{Ident, TokenStream};
use prost_build::{Method, Service};
use quote::{format_ident, quote};
use std::collections::{BTreeMap, HashMap};

pub struct ServiceSpec {
    pub side: Side,
    /// HTTP bindings keyed by the full name of the method.
    pub bindings: HashMap<String, Vec<Binding>>,
}

pub struct ServiceGenerator {
    /// Keyed by the full name of the service.
    specs: BTreeMap<String, ServiceSpec>,
    tonic: Box<dyn prost_build::ServiceGenerator>,
}

impl ServiceGenerator {
    pub fn new(specs: BTreeMap<String, ServiceSpec>) -> Self {
        let tonic = tonic_prost_build::configure()
            .build_transport(false)
            .service_generator();
        Self { specs, tonic }
    }
}

impl prost_build::ServiceGenerator for ServiceGenerator {
    fn generate(&mut self, service: Service, buf: &mut String) {
        let full_name = format!("{}.{}", service.package, service.proto_name);
        let spec = &self.specs[&full_name];
        let methods: Vec<_> = service
            .methods
            .iter()
            .map(|method| {
                Rpc::new(
                    &full_name,
                    method,
                    &spec.bindings[&format!("{full_name}.{}", method.proto_name)],
                )
            })
            .collect();
        if !methods.is_empty() {
            let glue = match spec.side {
                Side::Incoming => incoming(&service.name, &methods),
                Side::Outgoing => outgoing(&service.name, &methods),
            };
            let module = format_ident!("{}", rust_name(&tonic_module(&service.name)));
            buf.push_str(&quote!(pub use #module::*; pub mod #module { #glue }).to_string());
        }
        self.tonic.generate(service, buf);
    }

    fn finalize(&mut self, buf: &mut String) {
        self.tonic.finalize(buf);
    }

    fn finalize_package(&mut self, package: &str, buf: &mut String) {
        self.tonic.finalize_package(package, buf);
    }
}

struct Rpc<'a> {
    name: Ident,
    /// As in a gRPC path, but without the leading slash.
    full_name: String,
    input: syn::Path,
    output: syn::Path,
    bindings: &'a [Binding],
}

impl<'a> Rpc<'a> {
    fn new(service: &str, method: &Method, bindings: &'a [Binding]) -> Self {
        // Prost resolves types relative to the package module, which is the parent of ours.
        let path = |name: &str| {
            syn::parse_str(&format!("super::{name}")).expect("Prost produces valid type paths")
        };
        Self {
            name: format_ident!("{}", method.name),
            full_name: format!("{service}/{}", method.proto_name),
            input: path(&method.input_type),
            output: path(&method.output_type),
            bindings,
        }
    }

    fn handler(&self, index: usize) -> Ident {
        let name = self.name.to_string();
        format_ident!("http_{}_{}", name.trim_start_matches("r#"), index + 1)
    }
}

fn incoming(service: &str, methods: &[Rpc]) -> TokenStream {
    let controller = format_ident!("{service}Controller");
    let grpc_server = format_ident!("{service}GrpcServer");
    let http_router = format_ident!("{service}HttpRouter");
    let stubs = format_ident!("{}_server", tonic_module(service));
    let tonic_trait = format_ident!("{service}");
    let tonic_server = format_ident!("{service}Server");

    let controller_methods = methods.iter().map(
        |Rpc {
             name,
             input,
             output,
             ..
         }| {
            quote!(async fn #name(&self, meta: RequestMeta, req: #input) -> Result<#output>;)
        },
    );
    let bridge_methods = methods.iter().map(
        |Rpc {
             name,
             input,
             output,
             ..
         }| {
            quote! {
                async fn #name(
                    &self,
                    request: tonic::Request<#input>,
                ) -> std::result::Result<tonic::Response<#output>, tonic::Status> {
                    let meta = grpc_meta(&request);
                    let result = self.controller.#name(meta.clone(), request.into_inner()).await;
                    grpc_respond(&meta, result)
                }
            }
        },
    );
    let routes = methods.iter().flat_map(|method| {
        method.bindings.iter().enumerate().map(|(index, binding)| {
            let handler = method.handler(index);
            let verb = format_ident!("{}", binding.verb);
            let route = &binding.route;
            quote!(.route(#route, axum::routing::#verb(#handler::<C>)))
        })
    });
    let handlers = methods.iter().flat_map(|method| {
        method
            .bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| handler(&controller, method, index, binding))
    });

    quote! {
        use pod_core::{server::{grpc_meta, grpc_respond}, RequestMeta, Result};
        use std::sync::Arc;

        #[async_trait::async_trait]
        pub trait #controller: Send + Sync + 'static {
            #(#controller_methods)*
        }

        pub struct #grpc_server<C> {
            controller: Arc<C>,
        }

        impl<C: #controller> #grpc_server<C> {
            pub fn new(controller: Arc<C>) -> Self {
                Self { controller }
            }

            pub fn into_service(self) -> super::#stubs::#tonic_server<Self> {
                super::#stubs::#tonic_server::new(self)
            }
        }

        #[async_trait::async_trait]
        impl<C: #controller> super::#stubs::#tonic_trait for #grpc_server<C> {
            #(#bridge_methods)*
        }

        pub struct #http_router;

        impl #http_router {
            pub fn router<C: #controller>(controller: Arc<C>) -> axum::Router {
                axum::Router::new() #(#routes)* .with_state(controller)
            }
        }

        #(#handlers)*
    }
}

fn handler(controller: &Ident, method: &Rpc, index: usize, binding: &Binding) -> TokenStream {
    let Rpc { name, input, .. } = method;
    let handler = method.handler(index);
    let operation = operation(binding);
    let doc = format!(" {operation}");

    let source = match &binding.body {
        Body::Message => quote!(input.json().await?),
        // With no query fields this yields a default message, filled in from path and body below.
        _ => {
            let names = binding.query.iter().map(|field| &field.json_name);
            quote!(input.query(&[#(#names),*])?)
        }
    };
    let body = match &binding.body {
        Body::Field(field) => {
            let field = ident(field);
            Some(quote!(req.#field = input.json().await?;))
        }
        _ => None,
    };
    let path = binding.path.iter().enumerate().map(|(index, field)| {
        let target = ident(field);
        let name = &field.name;
        let index = proc_macro2::Literal::usize_unsuffixed(index);
        let value = quote!(input.path(#index, #name).await?);
        if field.optional {
            quote!(req.#target = Some(#value);)
        } else {
            quote!(req.#target = #value;)
        }
    });
    let mutable = (body.is_some() || !binding.path.is_empty()).then(|| quote!(mut));

    quote! {
        #[doc = #doc]
        async fn #handler<C: #controller>(
            axum::extract::State(controller): axum::extract::State<Arc<C>>,
            request: axum::extract::Request,
        ) -> axum::response::Response {
            pod_core::record_http_operation(#operation);
            let mut input = pod_core::server::HttpRequest::new(request);
            let meta = input.meta();
            let result = async {
                let #mutable req: #input = #source;
                #body
                #(#path)*
                controller.#name(meta, req).await
            }
            .await;
            input.respond(result)
        }
    }
}

fn outgoing(service: &str, methods: &[Rpc]) -> TokenStream {
    let client = format_ident!("{service}Client");
    let grpc_client = format_ident!("{service}GrpcClient");
    let http_client = format_ident!("{service}HttpClient");
    let transport_client = format_ident!("{service}TransportClient");
    let stubs = format_ident!("{}_client", tonic_module(service));

    let client_methods = methods.iter().map(
        |Rpc {
             name,
             input,
             output,
             ..
         }| {
            quote!(async fn #name(&self, meta: &RequestMeta, req: #input) -> Result<#output>;)
        },
    );
    let grpc_methods = methods.iter().map(
        |Rpc {
             name,
             full_name,
             input,
             output,
             ..
         }| {
            quote! {
                async fn #name(&self, meta: &RequestMeta, req: #input) -> Result<#output> {
                    let mut client = self.client.clone();
                    let request = self.config.grpc_request(meta, req);
                    self.config
                        .grpc_call(client.#name(request))
                        .await
                        .map_err(|error| error.with_upstream(#full_name))
                }
            }
        },
    );
    // Contracts are rejected unless every outgoing method has a primary binding.
    let http_methods = methods
        .iter()
        .map(|method| http_call(method, &method.bindings[0]));
    let transport_methods = methods.iter().map(
        |Rpc {
             name,
             input,
             output,
             ..
         }| {
            quote! {
                async fn #name(&self, meta: &RequestMeta, req: #input) -> Result<#output> {
                    match self {
                        Self::Grpc(client) => client.#name(meta, req).await,
                        Self::Http(client) => client.#name(meta, req).await,
                    }
                }
            }
        },
    );

    let has_path_values = methods.iter().any(|m| !m.bindings[0].path.is_empty());
    let path_value = has_path_values.then(|| {
        quote!(
            use pod_core::client::path_value;
        )
    });

    quote! {
        #path_value
        use pod_core::{
            client::{ClientConfig, HttpClient, Method},
            RequestMeta, Result, TransportKind,
        };

        #[async_trait::async_trait]
        pub trait #client: Send + Sync + 'static {
            #(#client_methods)*
        }

        #[derive(Clone)]
        pub struct #grpc_client {
            client: super::#stubs::#client<tonic::transport::Channel>,
            config: ClientConfig,
        }

        impl #grpc_client {
            #[doc = " Connects on first use. Must be called within a Tokio runtime."]
            pub fn new(config: ClientConfig) -> Result<Self> {
                let client = super::#stubs::#client::new(config.grpc_channel()?);
                Ok(Self { client, config })
            }
        }

        #[async_trait::async_trait]
        impl #client for #grpc_client {
            #(#grpc_methods)*
        }

        #[derive(Clone)]
        pub struct #http_client {
            client: HttpClient,
        }

        impl #http_client {
            pub fn new(config: &ClientConfig) -> Result<Self> {
                Ok(Self { client: HttpClient::new(config)? })
            }
        }

        #[async_trait::async_trait]
        impl #client for #http_client {
            #(#http_methods)*
        }

        #[doc = " Uses the transport selected by configuration."]
        #[derive(Clone)]
        pub enum #transport_client {
            Grpc(#grpc_client),
            Http(#http_client),
        }

        impl #transport_client {
            pub fn new(transport: TransportKind, config: ClientConfig) -> Result<Self> {
                Ok(match transport {
                    TransportKind::Grpc => Self::Grpc(#grpc_client::new(config)?),
                    TransportKind::Http => Self::Http(#http_client::new(&config)?),
                })
            }
        }

        #[async_trait::async_trait]
        impl #client for #transport_client {
            #(#transport_methods)*
        }
    }
}

fn http_call(method: &Rpc, binding: &Binding) -> TokenStream {
    let Rpc {
        name,
        full_name,
        input,
        output,
        ..
    } = method;
    let doc = format!(" {}", operation(binding));
    let verb = format_ident!("{}", binding.verb.to_uppercase());

    // Encode each path parameter into a local that the format string captures by name.
    let mut template = binding.template.clone();
    let mut path_values = TokenStream::new();
    for field in &binding.path {
        let local = format_ident!("path_{}", rust_name(&field.name).trim_start_matches("r#"));
        let name = &field.name;
        let value = field_ref(field);
        path_values.extend(quote!(let #local = path_value(#name, #value)?;));
        template = template.replace(&format!("{{{name}}}"), &format!("{{{local}}}"));
    }
    let path = if binding.path.is_empty() {
        quote!(#template)
    } else {
        quote!(&format!(#template))
    };
    let query = binding.query.iter().map(|field| {
        let name = &field.json_name;
        let value = field_ref(field);
        quote!(.query(#name, #value))
    });
    let body = match &binding.body {
        Body::None => None,
        Body::Message => Some(quote!(.json(&req)?)),
        Body::Field(field) => {
            let field = ident(field);
            Some(quote!(.json(&req.#field)?))
        }
    };
    let unused =
        binding.path.is_empty() && binding.query.is_empty() && matches!(binding.body, Body::None);
    let req = format_ident!("{}", if unused { "_req" } else { "req" });

    quote! {
        #[doc = #doc]
        async fn #name(&self, meta: &RequestMeta, #req: #input) -> Result<#output> {
            let result: Result<_> = async {
                #path_values
                self.client
                    .request(meta, Method::#verb, #path)
                    #(#query)*
                    #body
                    .send()
                    .await
            }
            .await;
            result.map_err(|error| error.with_upstream(#full_name))
        }
    }
}

/// An expression of type `Option<&T>` for a scalar field of `req`.
fn field_ref(field: &Field) -> TokenStream {
    let name = ident(field);
    if field.optional {
        quote!(req.#name.as_ref())
    } else {
        quote!(Some(&req.#name))
    }
}

fn ident(field: &Field) -> Ident {
    format_ident!("{}", rust_name(&field.name))
}

fn operation(binding: &Binding) -> String {
    format!("{} {}", binding.verb.to_uppercase(), binding.template)
}

/// Tonic's module name for a service, without the `_client` or `_server` suffix.
fn tonic_module(service: &str) -> String {
    let mut module = String::new();
    for (index, c) in service.chars().enumerate() {
        if index > 0 && c.is_uppercase() {
            module.push('_');
        }
        module.push(c.to_ascii_lowercase());
    }
    module
}
