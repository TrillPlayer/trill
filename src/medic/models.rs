//! Optional MTG weights. Only Trill's restricted helper loads ONNX Runtime.
use crate::{audio::job, media_worker as mw, server::Server};
use ort::{session::Session, value::Tensor};
use rustfft::{FftPlanner, num_complex::Complex32};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PACK: &str = include_str!("mtg.sha256");
pub const MODEL: &str = "MTG-EffNet-1/medic-1";
fn files() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    PACK.lines().map(|line| {
        let (sha, url) = line.split_once(' ').unwrap();
        (sha, url, &url[url.rfind('/').unwrap()..])
    })
}
fn root(s: &Server) -> PathBuf {
    s.cfg.data_dir.join("medic/mtg-1")
}
pub fn installed(s: &Server) -> bool {
    files().all(|(_, _, f)| root(s).join(&f[1..]).is_file())
}
pub fn runtime() -> Option<PathBuf> {
    let arch = std::env::consts::ARCH;
    [
        format!("/usr/lib/{arch}-linux-gnu"),
        "/usr/lib".into(),
        "/usr/lib64".into(),
    ]
    .into_iter()
    .flat_map(|d| {
        [
            "libonnxruntime.so.1.23",
            "libonnxruntime.so.1",
            "libonnxruntime.so",
            "libonnxruntime.so.1.22",
        ]
        .map(move |n| Path::new(&d).join(n))
    })
    .find(|p| p.is_file())
}
pub async fn download(s: &Server) -> Result<()> {
    let root = root(s);
    std::fs::create_dir_all(&root)?;
    let http = crate::outbound::client()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;
    for (sha, url, name) in files() {
        if !super::jobs::policy(s).mtg {
            return Err("Model installation disabled".into());
        }
        let path = root.join(&name[1..]);
        if std::fs::read(&path).is_ok_and(|bytes| digest(bytes) == sha) {
            continue;
        }
        let response = http
            .get(format!("https://essentia.upf.edu/models/{url}"))
            .send()
            .await?
            .error_for_status()?;
        let bytes = crate::outbound::bounded(response, 24 * 1024 * 1024).await?;
        if digest(&bytes) != sha {
            return Err(format!("Model checksum changed for {name}").into());
        }
        let temp = path.with_extension("part");
        std::fs::write(&temp, bytes)?;
        std::fs::rename(temp, path)?;
    }
    Ok(())
}
async fn clip(path: &Path, ms: u32, secs: usize) -> Result<Vec<u8>> {
    let mut rx = job::file(
        path,
        job::Output::Pcm {
            rate: 16000,
            bits: 16,
            channels: 1,
        },
        ms,
        None,
        "Medic",
    )?;
    let mut pcm = Vec::new();
    while let Some(part) = rx.recv().await {
        let part = part?;
        pcm.extend_from_slice(&part[..part.len().min(32000 * secs - pcm.len())]);
        if pcm.len() >= 32000 * secs {
            break;
        }
    }
    Ok(pcm)
}
pub async fn analyse(s: &Server, path: &Path, duration: u32) -> Result<Value> {
    use tokio::io::AsyncWriteExt;
    static WORKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _worker = WORKER.lock().await;
    if !super::jobs::policy(s).mtg {
        return Err("Model use is disabled".into());
    }
    if !installed(s) {
        return Err("Install the MTG pack in Medic first".into());
    }
    if runtime().is_none() {
        return Err("Install the ONNX Runtime shared library (1.22 or later)".into());
    }
    let mut pcm = vec![];
    if duration >= 42000 {
        for fraction in [2, 5, 8] {
            let part = clip(path, duration / 10 * fraction - 6000, 12)
                .await
                .unwrap_or_default();
            if part.len() < 160000 {
                pcm.clear();
                break;
            }
            pcm.extend(part);
        }
    }
    if pcm.is_empty() {
        pcm = clip(path, 0, 36).await?
    }
    if pcm.len() < 65536 {
        return Err("Too little audio for a reliable analysis".into());
    }
    let paths = files()
        .map(|(_, _, name)| root(s).join(&name[1..]))
        .collect::<Vec<_>>();
    let bindings = files()
        .zip(paths.iter())
        .map(|((_, _, target), file)| mw::Binding {
            file,
            target,
            writable: false,
        })
        .collect::<Vec<_>>();
    let mut cmd = mw::bound(&mw::exe()?, &bindings)?;
    cmd.arg("--medic-infer")
        .args(bindings.iter().map(|b| b.path()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let send = async move { input.write_all(&pcm).await };
    let (sent, result) = tokio::join!(send, child.wait_with_output());
    let result = result?;
    if !result.status.success() {
        let reason = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "Analysis failed. {}",
            reason.chars().take(300).collect::<String>()
        )
        .into());
    }
    sent?;
    Ok(serde_json::from_slice(&result.stdout)?)
}

// Slaney mel scale and area-normalised triangles, centred Hann frames.
fn mel(samples: &[f32]) -> Vec<f32> {
    let hz = |m: f32| {
        if m < 15. {
            m * 200. / 3.
        } else {
            1000. * (6.4f32).powf((m - 15.) / 27.)
        }
    };
    let high = 15. + 27. * 8f32.ln() / 6.4f32.ln();
    let edges = (0..98)
        .map(|i| hz(high * i as f32 / 97.))
        .collect::<Vec<_>>();
    let filters = edges
        .windows(3)
        .map(|f| {
            (0..257)
                .filter_map(|j| {
                    let h = j as f32 * 16000. / 512.;
                    let w = ((h - f[0]) / (f[1] - f[0])).min((f[2] - h) / (f[2] - f[1]));
                    (w > 0.).then_some((j, w * 2. / (f[2] - f[0])))
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut plan = FftPlanner::new();
    let fft = plan.plan_fft_forward(512);
    let window: [f32; 512] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 512.).cos());
    let mut frame = [Complex32::default(); 512];
    let mut result = vec![];
    for start in (0..samples.len()).step_by(256) {
        for i in 0..512 {
            frame[i] = Complex32::new(
                samples
                    .get((start + i).wrapping_sub(256))
                    .copied()
                    .unwrap_or(0.)
                    * window[i],
                0.,
            );
        }
        fft.process(&mut frame);
        for filter in &filters {
            let energy = filter
                .iter()
                .map(|&(i, w)| frame[i].norm_sqr() * w)
                .sum::<f32>();
            result.push((1. + 10000. * energy).log10());
        }
    }
    result.truncate(result.len() / (128 * 96) * 128 * 96);
    result
}
fn mean(v: &[f32], n: usize) -> Vec<f32> {
    let mut avg = vec![0.; n];
    for (i, x) in v.iter().enumerate() {
        avg[i % n] += x / (v.len() / n) as f32
    }
    avg
}
fn ranked(v: &[f32], labels: &Value) -> Value {
    let mut indices = (0..v.len()).collect::<Vec<_>>();
    indices.sort_by(|a, b| v[*b].total_cmp(&v[*a]));
    Value::Array(
        indices
            .into_iter()
            .take(8)
            .map(|i| json!([labels[i], v[i]]))
            .collect(),
    )
}
fn load(path: &Path) -> Result<Session> {
    Ok(Session::builder()?
        .with_intra_threads(1)?
        .with_inter_threads(1)?
        .commit_from_file(path)?)
}
pub fn infer() -> Result<()> {
    let mut paths = std::collections::HashMap::new();
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    if args.len() != files().count() {
        return Err("Incomplete model pack".into());
    }
    for ((sha, _, name), arg) in files().zip(args) {
        let path = PathBuf::from(arg);
        if digest(std::fs::read(&path)?) != sha {
            return Err("Invalid model digest".into());
        }
        paths.insert(&name[1..], path);
    }
    let mut bytes = vec![];
    std::io::stdin().take(36 * 32000).read_to_end(&mut bytes)?;
    let x = bytes
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.)
        .collect::<Vec<_>>();
    let input = mel(&x);
    let n = input.len() / (128 * 96);
    if n == 0 {
        return Err("Insufficient audio".into());
    }
    ort::init_from(runtime().ok_or("Missing ONNX Runtime")?.display())
        .with_telemetry(false)
        .commit()?;
    let mut net = load(&paths["discogs-effnet-bsdynamic-1.onnx"])?;
    let result = net.run(ort::inputs![Tensor::from_array(([n, 128, 96], input))?])?;
    let embedding = result["embeddings"].try_extract_tensor::<f32>()?.1;
    let labels = |key: &str| -> Result<Value> {
        Ok(serde_json::from_slice::<Value>(&std::fs::read(&paths[key])?)?["classes"].take())
    };
    let mut out = json!({"model":MODEL,"styles":ranked(&mean(result["activations"].try_extract_tensor::<f32>()?.1,400),&labels("discogs-effnet-bs1-1.json")?)});
    for (name, path) in &paths {
        let Some(key) = name.strip_suffix("-discogs-effnet-1.onnx") else {
            continue;
        };
        let mut head = load(path)?;
        let outputs = head.run(ort::inputs![Tensor::from_array((
            [n, 1280],
            embedding.to_vec()
        ))?])?;
        let (_, values) = outputs["activations"].try_extract_tensor::<f32>()?;
        let avg = mean(values, values.len() / n);
        if avg.len() == 2 {
            let field = key.trim_start_matches("mood_").trim_start_matches("voice_");
            let field = if field == "danceability" {
                "danceable"
            } else {
                field
            };
            out[field] = json!(avg[usize::from(matches!(field, "sad" | "relaxed"))]);
        } else {
            let names = labels(&name.replace(".onnx", ".json"))?;
            if let Some(i) = names
                .as_array()
                .and_then(|v| v.iter().position(|x| x == "energetic"))
            {
                out["energetic"] = json!(avg[i]);
            }
            out[key] = ranked(&avg, &names);
        }
    }
    let get = |k: &str| out[k].as_f64().unwrap_or_default();
    out["energy"] = json!(
        0.4 * get("aggressive")
            + 0.4 * (1. - get("relaxed"))
            + 0.2 * (get("energetic") * 3.).min(1.)
    );
    let mut rms: Vec<f32> = x
        .chunks_exact(1600)
        .map(|v| 10. * (v.iter().map(|x| x * x).sum::<f32>() / 1600. + 1e-12).log10())
        .collect();
    rms.sort_by(f32::total_cmp);
    out["dynamics_db"] = json!(rms[9 * rms.len() / 10] - rms[rms.len() / 10]);
    let fft = FftPlanner::new().plan_fft_forward(1600);
    let (mut top, mut total) = (0., 0.);
    for chunk in x.chunks_exact(1600) {
        let mut v = chunk
            .iter()
            .enumerate()
            .map(|(i, x)| {
                Complex32::new(
                    x * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 1599.).cos()),
                    0.,
                )
            })
            .collect::<Vec<_>>();
        fft.process(&mut v);
        for (i, p) in v[..801].iter().enumerate() {
            total += p.norm_sqr();
            if i >= 400 {
                top += p.norm_sqr();
            }
        }
    }
    out["brightness"] = json!(top / (total + 1e-15));
    println!("{out}");
    Ok(())
}

#[test]
fn silence_has_finite_bands() {
    let bands = mel(&vec![0.; 32000 * 2]);
    assert_eq!(bands.len(), 128 * 96);
    assert!(bands.iter().all(|v| *v == 0.));
}
fn digest(b: impl AsRef<[u8]>) -> String {
    Sha256::digest(b)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
