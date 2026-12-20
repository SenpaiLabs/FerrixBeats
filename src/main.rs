// Copyright (c) 2026 SenpaiLabs
// SPDX-License-Identifier: MIT
// https://github.com/senpailabs/FerriXBeats

use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use ferrix_beats::bot::client::ConnectedTelegram;
use ferrix_beats::bot::router::run_bot_updates;
use ferrix_beats::check::PreflightReady;
use ferrix_beats::cli::{
    clean_downloads_dir, format_fatal_error, parse_cli_mode, preflight_and_connect,
    run_check_command, run_gen_session, send_logger_notice, CliMode,
};
use ferrix_beats::contracts::{BotRepo, CallBackend, CallEvent, StorageChannel};
use ferrix_beats::db::repo::MongoRepo;
use ferrix_beats::ffi::TelegramNtgBackend;
use ferrix_beats::i18n::I18n;
use ferrix_beats::media::cookies::{refresh_cookies, COOKIES_FILE};
use ferrix_beats::monitor::{run_finished_loop, run_lifecycle_monitor};
use ferrix_beats::player::stop;
use ferrix_beats::state::AppState;
use reqwest::Client as HttpClient;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

async fn run_call_events_loop(state: AppState) {
    let mut rx = state.call_backend.subscribe_events();
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            ev = rx.recv() => match ev {
                Ok(CallEvent::ConnectionClosed { chat_id, .. }) => {
                    if let Some(p) = state.existing_player(chat_id).await {
                        let _ = stop(&p, &state.player_deps()).await;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

async fn wait_for_shutdown_signal() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => Ok(res?),
            _ = sigterm.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        Ok(tokio::signal::ctrl_c().await?)
    }
}

async fn run() -> anyhow::Result<()> {
    loop {
        let tracker = TaskTracker::new();
        let (report, ready) = preflight_and_connect(Path::new("config.toml"), &tracker).await;
        print!("{}", report.format_report());
        if let Some(ready) = ready {
            let clients_for_cleanup = ready.connected.clients.clone();
            let res = init_and_run(ready, tracker.clone()).await;
            if res.is_err() {
                clients_for_cleanup.shutdown();
                tracker.close();
                tracker.wait().await;
            }
            return res;
        }
        tracker.close();
        tracker.wait().await;

        let Some(wait_secs) = report.retry_after_secs else {
            anyhow::bail!("startup self-check failed; see checklist above");
        };
        let cooldown = std::time::Duration::from_secs(u64::from(wait_secs).saturating_add(2));
        warn!(
            wait_secs,
            "Telegram FLOOD_WAIT during startup; sleeping before retrying"
        );
        tokio::select! {
            _ = tokio::time::sleep(cooldown) => {}
            res = wait_for_shutdown_signal() => {
                res?;
                anyhow::bail!("shutdown requested during Telegram FLOOD_WAIT cooldown");
            }
        }
    }
}

async fn init_and_run(ready: PreflightReady, tracker: TaskTracker) -> anyhow::Result<()> {
    let logger_id = ready.cfg.logger_id;
    let clients = ready.connected.clients.clone();
    let bot_username = clients.bot_username.clone();
    let sessions_len = ready.cfg.sessions.len();

    let (state, connected, finished_rx, shutdown) =
        match prepare_state(ready, tracker.clone()).await {
            Ok(parts) => parts,
            Err(err) => {
                send_logger_notice(
                    &clients,
                    logger_id,
                    format!("Ferrix Beats failed to start: {}", format_fatal_error(&err)),
                )
                .await;
                return Err(err);
            }
        };

    send_logger_notice(
        state.responder.as_ref(),
        state.config.logger_id,
        format!("Ferrix Beats started (@{bot_username}, {sessions_len} assistant(s))."),
    )
    .await;

    run_until_shutdown(state, connected, finished_rx, tracker, shutdown).await
}

async fn prepare_state(
    ready: PreflightReady,
    tracker: TaskTracker,
) -> anyhow::Result<(
    AppState,
    ConnectedTelegram,
    mpsc::UnboundedReceiver<(i64, u64)>,
    CancellationToken,
)> {
    let PreflightReady {
        cfg,
        ytdlp_bin,
        ffmpeg_bin,
        mongo,
        connected,
    } = ready;
    let i18n = I18n::load(Path::new("locales"), &cfg.default_lang)?;
    clean_downloads_dir(&cfg.downloads_dir)?;
    let http = HttpClient::new();
    if let Err(err) = refresh_cookies(cfg.cookie_url.as_ref(), &http, Path::new(COOKIES_FILE)).await
    {
        warn!(error = %err, "Failed to download cookies file from COOKIE_URL");
    }

    info!(
        locales = i18n.available_languages().len(),
        owner_id = cfg.owner_id,
        sessions = cfg.sessions.len(),
        "Ferrix Beats ready"
    );

    let repo: Arc<dyn BotRepo> = Arc::new(MongoRepo::new(mongo));
    let shutdown = CancellationToken::new();
    let bot_username = connected.clients.bot_username.clone();
    let responder = Arc::new(connected.clients.clone());
    let storage: Arc<dyn StorageChannel> = Arc::new(connected.clients.clone());
    let call_backend: Arc<dyn CallBackend> = Arc::new(
        TelegramNtgBackend::new(
            Some(connected.clients.bot.clone()),
            connected.clients.assistants.clone(),
        )?
        .with_bot_peer_refs(connected.clients.bot_peer_refs()),
    );
    let (finished_tx, finished_rx) = mpsc::unbounded_channel();
    let state = AppState::new(
        cfg,
        repo,
        i18n,
        responder,
        bot_username,
        ytdlp_bin,
        ffmpeg_bin,
        call_backend,
        Some(storage),
        finished_tx,
        tracker,
        shutdown.clone(),
    );

    Ok((state, connected, finished_rx, shutdown))
}

async fn run_until_shutdown(
    state: AppState,
    connected: ConnectedTelegram,
    finished_rx: mpsc::UnboundedReceiver<(i64, u64)>,
    tracker: TaskTracker,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let clients_for_loop = connected.clients.clone();
    let finished_handle = tracker.spawn(run_finished_loop(state.clone(), finished_rx));
    let lifecycle_handle = tracker.spawn(run_lifecycle_monitor(state.clone()));
    let call_events_handle = tracker.spawn(run_call_events_loop(state.clone()));
    let mut updates_handle = tracker.spawn(run_bot_updates(
        state.clone(),
        clients_for_loop,
        connected.bot_updates,
        shutdown.clone(),
        tracker.clone(),
    ));

    info!("Bot is running; waiting for shutdown signal");
    let mut fatal_err: Option<anyhow::Error> = None;
    tokio::select! {
        res = wait_for_shutdown_signal() => {
            res?;
            info!("Shutdown signal received; stopping active players");
            shutdown.cancel();
        }
        _ = shutdown.cancelled() => info!("Internal shutdown requested; draining tasks"),
        res = &mut updates_handle => {
            match res {
                Ok(Ok(())) if shutdown.is_cancelled() => {
                    info!("Update loop stopped after shutdown request");
                }
                Ok(Ok(())) => {
                    error!("Telegram update loop exited unexpectedly");
                    shutdown.cancel();
                    fatal_err = Some(anyhow::anyhow!("Telegram update loop exited unexpectedly"));
                }
                Ok(Err(err)) => {
                    error!(error = %err, "Telegram update loop failed");
                    shutdown.cancel();
                    fatal_err = Some(err.into());
                }
                Err(err) => {
                    error!(error = %err, "Telegram update loop task panicked");
                    shutdown.cancel();
                    fatal_err = Some(err.into());
                }
            }
        }
    }

    state.stop_all_players().await;
    if let Some(ref err) = fatal_err {
        send_logger_notice(
            state.responder.as_ref(),
            state.config.logger_id,
            format!("Ferrix Beats fatal error: {}", format_fatal_error(err)),
        )
        .await;
    }
    connected.clients.shutdown();
    tracker.close();
    if fatal_err.is_none() {
        let _ = updates_handle.await;
    }
    let _ = finished_handle.await;
    let _ = lifecycle_handle.await;
    let _ = call_events_handle.await;
    tracker.wait().await;

    if let Some(err) = fatal_err {
        return Err(err);
    }

    if state.restart_requested.load(Ordering::Acquire) {
        let exe = std::env::current_exe()?;
        let args: Vec<String> = std::env::args().skip(1).collect();
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = Command::new(exe).args(args).exec();
            return Err(err.into());
        }
        #[cfg(windows)]
        {
            Command::new(exe).args(args).spawn()?;
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match parse_cli_mode(std::env::args()) {
        Ok(CliMode::GenSession) => match run_gen_session().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Session generation failed: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(CliMode::Check) => run_check_command().await,
        Ok(CliMode::RunBot) => {
            init_tracing();
            match run().await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    let msg = format_fatal_error(&err);
                    error!("{msg}");
                    eprintln!("Startup error: {msg}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(flag) => {
            eprintln!("Unknown option: {flag}\nUsage: ferrix-beats [--gen-session | --check]");
            ExitCode::FAILURE
        }
    }
}
