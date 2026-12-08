// Copyright (c) 2026 Fouzi Djaafri
//
// See the NOTICE file(s) distributed with this work for additional
// information regarding copyright ownership.
//
// This program and the accompanying materials are made available under the
// terms of the Apache License 2.0 which is available at
// https://www.apache.org/licenses/LICENSE-2.0
//
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{Shell, generate};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;

use vxvhal::mapping::Mapping;
use vxvhal::pb::vhal::vehicle_server_server::VehicleServerServer;
use vxvhal::server::Vhal;
use vxvhal::signals::Signals;

/// Serve Android Automotive's gRPC Vehicle HAL from VSS signals in an Eclipse Kuksa databroker.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Print a JSON readiness event on stdout; diagnostics remain on stderr.
    #[arg(long)]
    json: bool,
    /// Address to serve the VehicleServer on.
    #[arg(
        long,
        env = "KUKSA_ANDROID_VHAL_LISTEN",
        default_value = "127.0.0.1:9300"
    )]
    listen: std::net::SocketAddr,
    /// The Kuksa databroker (kuksa.val.v2).
    #[arg(
        long,
        env = "KUKSA_ANDROID_VHAL_DATABROKER",
        default_value = "http://127.0.0.1:55555"
    )]
    databroker: String,
    /// PEM CA certificate for the Databroker HTTPS endpoint.
    #[arg(long, env = "KUKSA_ANDROID_VHAL_DATABROKER_CA")]
    databroker_ca: Option<PathBuf>,
    /// File containing the Databroker JWT bearer token.
    #[arg(long, env = "KUKSA_ANDROID_VHAL_DATABROKER_TOKEN_FILE")]
    databroker_token_file: Option<PathBuf>,
    /// The VSS-to-AAOS mapping table.
    #[arg(
        long,
        env = "KUKSA_ANDROID_VHAL_MAPPING",
        default_value = "mappings/default.yaml"
    )]
    mapping: PathBuf,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Generate a shell completion script on stdout.
    Completions { shell: Shell },
    /// Generate the manual page in roff format on stdout.
    Man,
}

fn main() -> std::process::ExitCode {
    let args = Args::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("vxvhal: cannot start the async runtime: {error}");
            return std::process::ExitCode::from(3);
        }
    };
    let result = runtime.block_on(run(args));
    // A blocking file read cannot be cancelled, and dropping the runtime would wait for it
    // indefinitely. Give such work as long as open calls get, then exit.
    runtime.shutdown_timeout(DRAIN);
    if let Err(error) = result {
        eprintln!("vxvhal: {error}");
        return std::process::ExitCode::from(3);
    }
    std::process::ExitCode::SUCCESS
}

async fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(command) = args.command {
        match command {
            Command::Completions { shell } => {
                generate(
                    shell,
                    &mut Args::command(),
                    "vxvhal",
                    &mut std::io::stdout(),
                );
            }
            Command::Man => clap_mangen::Man::new(Args::command()).render(&mut std::io::stdout())?,
        }
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let mapping = Mapping::load(&args.mapping)?;
    let ca = args
        .databroker_ca
        .as_ref()
        .map(std::fs::read)
        .transpose()
        .map_err(|error| format!("cannot read Databroker CA certificate: {error}"))?;
    let signals = Signals::with_credentials(
        &args.databroker,
        &mapping.properties,
        ca,
        args.databroker_token_file,
    )?;
    let listener = TcpListener::bind(args.listen).await?;
    let listen = listener.local_addr()?;
    tokio::spawn(signals.clone().run());
    tracing::info!(
        listen = %listen,
        databroker = %args.databroker,
        properties = mapping.properties.len(),
        "vxvhal serving"
    );
    if args.json {
        println!(
            "{}",
            serde_json::json!({"event": "listening", "listen": listen.to_string()})
        );
    }
    let stop = Arc::new(Notify::new());
    let server = Server::builder()
        .add_service(VehicleServerServer::new(Vhal::new(
            mapping.index(),
            signals,
        )))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), {
            let stop = stop.clone();
            async move { stop.notified().await }
        });
    tokio::pin!(server);
    tokio::select! {
        served = &mut server => return served.map_err(Into::into),
        () = stopped() => {}
    }
    // Stop accepting, then give open calls a moment: CarService holds its property stream open for
    // as long as the guest runs, so a graceful shutdown alone would wait for the guest.
    tracing::info!("vxvhal stopping");
    stop.notify_one();
    match tokio::time::timeout(DRAIN, server).await {
        Ok(served) => served.map_err(Into::into),
        Err(_) => Ok(()),
    }
}

/// How long open calls may take to finish once vxvhal is asked to stop.
const DRAIN: Duration = Duration::from_secs(2);

/// Resolves on SIGINT or SIGTERM. A container runtime stops its entrypoint with SIGTERM, and as
/// PID 1 vxvhal gets no default action for it, so it must handle it to stop at all.
async fn stopped() {
    let mut term = signal(SignalKind::terminate()).expect("install the SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
