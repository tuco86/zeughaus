//! Endpoints on a `weida::SimNet`, for the tests that dial a fake CI or
//! worker.

use std::net::SocketAddr;

use weida::{
    Binding, EndpointAddr, Identity, Listener, Network, Runtime, RuntimeConfig, ServerTls, SimNet,
    Trust,
};

/// A runtime configuration on `net`, the network of one test.
pub(crate) fn config(net: &SimNet) -> RuntimeConfig {
    RuntimeConfig {
        network: Network::sim(net),
        ..RuntimeConfig::default()
    }
}

/// A bound listener and the pinned URL that reaches it. The binding and the
/// runtime are held for as long as the endpoint lives.
pub(crate) struct Endpoint {
    url: String,
    listener: Listener,
    _binding: Binding,
    _runtime: Runtime,
}

impl Endpoint {
    /// The pinned `weida://sha256:<fp>@127.0.0.1:<port>/`.
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// The namespace the test registers its paths on.
    pub(crate) fn listener(&self) -> &Listener {
        &self.listener
    }
}

/// An endpoint on `net` at 127.0.0.1 under a fresh key, and the one fresh
/// client key it admits.
pub(crate) async fn endpoint(net: &SimNet) -> (Endpoint, Identity) {
    let server = Identity::generate_for(["127.0.0.1"]).expect("server identity");
    let fingerprint = server.fingerprint().expect("server fingerprint");
    let client = Identity::generate_for(["client"]).expect("client identity");
    let trust = Trust::by_address().and_pin(client.fingerprint().expect("client fingerprint"));
    let runtime = Runtime::new(config(net)).expect("runtime");
    let listener = runtime.listener();
    let binding = listener
        .bind_quic(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            ServerTls::new(server).require_client(trust),
        )
        .await
        .expect("an endpoint on the SimNet");
    let url = EndpointAddr {
        host: "127.0.0.1".to_owned(),
        port: Some(binding.local_addr().port()),
        path: "/".to_owned(),
        peer: Some(fingerprint),
    }
    .to_string();
    let endpoint = Endpoint {
        url,
        listener,
        _binding: binding,
        _runtime: runtime,
    };
    (endpoint, client)
}
