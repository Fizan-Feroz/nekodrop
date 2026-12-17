// SPDX-License-Identifier: GPL-2.0-only
use crate::{selftest, tls::Identity, Config, Engine, DEFAULT_PORT};
use nekodrop_plugin_sdk::{dispatch_message, NekoDropPlugin, PluginContext, PluginLaunchOptions};
use serde_json::Value;
use std::{
    env,
    io::{self, BufRead},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};
use tokio::net::TcpListener;

struct Plugin {
    engine: Arc<Engine>,
    config: Config,
    jobs: Vec<tokio::task::JoinHandle<()>>,
}
impl NekoDropPlugin for Plugin {
    fn on_config(&mut self, _: &PluginContext, v: &Value) {
        let c = &mut self.config;
        let nonblank = |key: &str| v[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        if let Some(s) = nonblank("deviceName").or_else(|| nonblank("name")) {
            c.name = s.into()
        }
        if let Some(s) = nonblank("saveFolder").or_else(|| nonblank("folder")) {
            c.folder = s.into()
        }
        if let Some(on) = v["preserveTimestamps"].as_bool() {
            c.preserve_timestamps = on
        }
        if let Some(on) = v["discoverable"].as_bool() {
            c.discoverable = on
        }
        if let Some(on) = v["takeAll"].as_bool() {
            c.take_all = on
        }
        self.engine.configure(c.clone())
    }
    fn on_send(&mut self, _: &PluginContext, id: &str, peer: &str, files: &[String]) {
        self.jobs.push(self.engine.send_files(id, peer, files))
    }
    fn on_send_urls(&mut self, _: &PluginContext, id: &str, peer: &str, urls: &[String]) {
        self.jobs.push(self.engine.send_urls(id, peer, urls))
    }
    fn on_answer(&mut self, _: &PluginContext, id: &str, accept: bool) {
        self.engine.answer(id, accept)
    }
    fn on_cancel(&mut self, _: &PluginContext, id: &str) {
        self.engine.cancel(id)
    }
    fn on_look(&mut self, _: &PluginContext, on: bool) {
        self.engine.look(on)
    }
}

pub fn run_from_args(raw_args: Vec<String>) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run_async(raw_args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run_async(raw_args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = raw_args
        .into_iter()
        .map(|a| match a.as_str() {
            "--outdir" => "--folder".into(),
            _ if a.starts_with("--outdir=") => a.replacen("--outdir=", "--folder=", 1),
            _ => a,
        })
        .collect();
    let opts = PluginLaunchOptions::parse(&args);
    let mut args = opts.extra_args.iter();
    let mut port = DEFAULT_PORT;
    let mut take_all = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--selftest" => {
                selftest::run().await?;
                println!("PASS LocalSend loopback");
                return Ok(());
            }
            "--port" => port = args.next().ok_or("missing port")?.parse()?,
            "--take-all" => take_all = true,
            _ => {
                if let Some(n) = arg.strip_prefix("--port=") {
                    port = n.parse()?
                }
            }
        }
    }
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or(env::current_dir()?);
    let data = if opts.data_folder.is_empty() {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("nekodrop")
    } else {
        opts.data_folder.into()
    };
    let folder = if opts.save_folder.is_empty() {
        home.join("Downloads/nekodrop")
    } else {
        opts.save_folder.into()
    };
    let name = if opts.device_name.is_empty() {
        env::var("COMPUTERNAME").unwrap_or_else(|_| "NekoDrop".into())
    } else {
        opts.device_name
    };
    let mut config = Config::new(name, folder);
    config.take_all = take_all;
    let identity = Identity::load(Some(&data))?;

    let bind = "0.0.0.0";
    #[cfg(debug_assertions)]
    let bind = if let Ok(value) = env::var("NEKODROP_TEST_LOOPBACK_PORT") {
        port = value.parse()?;
        "127.0.0.1"
    } else {
        bind
    };
    let listener = TcpListener::bind((bind, port)).await?;
    let (engine, mut events) = Engine::new(config.clone(), identity, listener.local_addr()?.port());
    let ctx = PluginContext::new(io::stdout(), io::stderr());
    let out = ctx.clone();
    let writer = tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            out.send_json(&e)?
        }
        Ok::<_, io::Error>(())
    });
    let server = tokio::spawn(engine.clone().serve(listener));
    if bind != "127.0.0.1" {
        if let Err(e) = engine.discover() {
            ctx.log(&format!("LocalSend discovery unavailable: {e}"))
        }
    }
    let mut plugin = Plugin {
        engine,
        config,
        jobs: vec![],
    };
    let (tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    while let Some(line) = lines.recv().await {
        if line.trim() == "quit" {
            break;
        }
        if let Ok(msg) = serde_json::from_str::<Value>(&line) {
            if msg["do"]=="buffers"{
                ctx.send_json(&nekodrop_transfer::tuning::command("localsend",&msg))?;
                continue;
            }
            if !dispatch_message(&mut plugin, &ctx, &msg) {
                break;
            }
        }
        plugin.jobs.retain(|h| !h.is_finished());
    }
    plugin.engine.shutdown();
    for job in plugin.jobs {
        let _ = job.await;
    }
    server.await?;
    drop(plugin.engine);
    writer.await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_keeps_active_values_and_uses_nonblank_aliases() {
        let config = Config::new("Alice".into(), "downloads".into());
        let (engine, _) = Engine::new(config.clone(), Identity::load(None).unwrap(), 0);
        let mut plugin = Plugin {
            engine,
            config,
            jobs: vec![],
        };
        let ctx = PluginContext::new(io::sink(), io::sink());
        plugin.on_config(
            &ctx,
            &json!({
                "deviceName": " ", "name": "", "saveFolder": "", "folder": "  "
            }),
        );
        assert_eq!(plugin.config.name, "Alice");
        assert_eq!(plugin.config.folder, PathBuf::from("downloads"));

        plugin.on_config(
            &ctx,
            &json!({
                "deviceName": "", "name": " Bob ", "saveFolder": " ", "folder": " new folder "
            }),
        );
        assert_eq!(plugin.config.name, "Bob");
        assert_eq!(plugin.config.folder, PathBuf::from("new folder"));
    }
}
