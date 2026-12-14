//! The server account can manage Medic without an HTTP admin credential.
use super::{Server, jobs};
use clap::Parser;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};
fn socket(dir: &Path) -> PathBuf {
    dir.join("medic.sock")
}
pub fn listen(s: Arc<Server>) -> std::io::Result<()> {
    let path = socket(&s.cfg.data_dir);
    if let Ok(md) = path.symlink_metadata()
        && md.file_type().is_socket()
        && std::os::unix::net::UnixStream::connect(&path).is_err()
    {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    tokio::spawn(async move {
        while let Ok((mut pipe, _)) = listener.accept().await {
            if !pipe
                .peer_cred()
                .is_ok_and(|p| p.uid() == unsafe { libc::geteuid() })
            {
                continue;
            }
            let s = s.clone();
            tokio::spawn(async move {
                let mut buf = vec![];
                if !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        (&mut pipe).take(16384).read_to_end(&mut buf)
                    )
                    .await,
                    Ok(Ok(_))
                ) {
                    return;
                }
                let Ok(v) = serde_json::from_slice::<Value>(&buf) else {
                    return;
                };
                let action = v["action"].as_str().unwrap_or_default().to_owned();
                let out = jobs::command(&s, v)
                    .await
                    .unwrap_or_else(|e| json!({"failed":e.to_string()}));
                if action != "status" {
                    s.audit("medic.cli", None, None, action);
                }
                let _ = pipe.write_all(out.to_string().as_bytes()).await;
            });
        }
    });
    Ok(())
}
#[derive(Parser)]
#[command(
    name = "trill medic",
    about = "Control Medic on the running local server. Scan creates a preview. Configure online sources and model licences in Medic first."
)]
struct Args {
    #[arg(default_value="status",value_parser=["status","doctor","scan","pause","resume","abandon","accept","write","retry","models","configure","remove"])]
    action: String,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    watch: bool,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    album: Option<u32>,
    #[arg(long)]
    track: Option<u32>,
    #[arg(long)]
    offset: Option<u32>,
    #[arg(long)]
    confirm: bool,
    #[arg(long,value_parser=["original","none"])]
    backup: Option<String>,
    #[arg(long,value_parser=["none","tags","audio"])]
    verify: Option<String>,
    #[arg(long)]
    writers: Option<usize>,
    #[arg(long)]
    mib_s: Option<u32>,
    #[arg(long)]
    files_min: Option<u32>,
}
async fn send(path: &Path, v: Value) -> jobs::Result<Value> {
    let mut stream = UnixStream::connect(path)
        .await
        .map_err(|e| format!("Cannot reach {}. Is Trill running? {e}", path.display()))?;
    stream.write_all(v.to_string().as_bytes()).await?;
    stream.shutdown().await?;
    let mut data = vec![];
    stream.take(4 << 20).read_to_end(&mut data).await?;
    let result: Value = serde_json::from_slice(&data)?;
    if let Some(e) = result["failed"].as_str() {
        return Err(e.to_owned().into());
    }
    Ok(result)
}
pub fn cli() -> jobs::Result<()> {
    let a = Args::parse_from(std::env::args_os().skip(1));
    let path = socket(&a.data_dir.unwrap_or_else(crate::config::default_data_dir));
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async{
        let mut action=a.action.as_str();
        if a.backup.is_some()||a.verify.is_some()||a.writers.is_some()||a.mib_s.is_some()||a.files_min.is_some(){
            if action!="configure"{return Err("Use medic configure to change persistent safety or speed settings".into())}
            let mut p=send(&path,json!({"action":"status"})).await?["policy"].take();
            if let Some(b)=a.backup{p["backup"]=json!(b=="original");}
            if let Some(v)=a.verify{p["verify"]=json!(v);}
            if let Some(v)=a.writers{p["writers"]=json!(v);}
            if let Some(v)=a.mib_s{p["mib_s"]=json!(v);}
            if let Some(v)=a.files_min{p["files_min"]=json!(v);}
            send(&path,json!({"action":"save","policy":p})).await?;
        }
        if matches!(action,"configure"|"doctor"){action="status";}
        if action!="scan" && (a.album.is_some()||a.track.is_some()){return Err("Track and album selectors only apply to scan".into())}
        loop{
            let v=send(&path,json!({"action":action,"confirm":a.confirm,"album":a.album,"id":a.track,"offset":a.offset})).await?;
            if a.json{println!("{v}");}
            else if action=="status"{
                if a.watch{print!("\x1b[2J\x1b[H");}
                println!("Medic   {}   {} jobs/min   {} writers\n{}\nONNX {}   MTG pack {}   {}",
                    if v["paused"]==true{"paused"}else if v["running"]==true{"running"}else{"idle"},v["rate"],v["policy"]["writers"],v["counts"],v["runtime"],v["models"],v["error"].as_str().unwrap_or_default());
                println!("Server {:.0} MiB    {:.1} MiB/s of music    {:.1} MiB planned    Backups {}    Verify {}",
                    v["rss_kib"].as_f64().unwrap_or_default()/1024.,
                    v["written_bytes_min"].as_f64().unwrap_or_default()/62914560.,
                    v["planned_bytes"].as_f64().unwrap_or_default()/1048576.,
                    v["policy"]["backup"],v["policy"]["verify"]);
                if let Some(t)=v["retry"].as_i64().and_then(|x|chrono::DateTime::from_timestamp(x,0)){println!("Next catalogue retry {t}");}
                for row in v["rows"].as_array().into_iter().flatten().take(8){println!("{}  {}  {}",row["status"],row["path"],row["reason"].as_str().unwrap_or_default());}
            }else{println!("Medic accepted {action}");}
            if !a.watch{break}
            action="status";
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        Ok(())
    })
}
