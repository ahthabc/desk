//! 仅供回环性能测试。重复播放一秒 1080p30 BGRA 测试片，按实际经过时间取帧。
//! 单独的编码线程和有界队列避免拖慢设备的信令处理。
use super::*;
use std::io::{Read, Seek, SeekFrom};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;

pub fn start(tx: mpsc::Sender<(u32, Encoded)>) -> Result<mpsc::Sender<Command>> {
    let mut source = std::fs::File::open(env::var("DESK_TEST_BGRA")?)?;
    let size = u64::from(WIDTH * HEIGHT * 4);
    ensure!(source.metadata()?.len() == size * 30);
    let (requests, mut rx) = mpsc::channel(1);
    std::thread::spawn(move || {
        let mut encode = || -> Result<()> {
            let mut encoder = Vp9Encoder::new(WIDTH, HEIGHT)?;
            let mut pixels = Pixels {
                width: WIDTH,
                height: HEIGHT,
                bgra: vec![0; size as usize],
            };
            let start = Instant::now();
            while let Some(Command::Capture {
                force,
                bitrate,
                fps,
                epoch,
            }) = rx.blocking_recv()
            {
                let n = (start.elapsed().as_nanos() * 30 / 1_000_000_000) % 30;
                source.seek(SeekFrom::Start(size * n as u64))?;
                source.read_exact(&mut pixels.bgra)?;
                // 低 20 位毫秒时间戳，按 32×32 块重复三遍，接收端丢弃三份读数不一致的时间样本。
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u32;
                for row in pixels.bgra.chunks_exact_mut(WIDTH as usize * 4).take(32) {
                    for (i, block) in row.chunks_exact_mut(32 * 4).enumerate() {
                        block.fill(if stamp & (1 << (i % 20)) != 0 {
                            240
                        } else {
                            16
                        });
                    }
                }
                let frame = encoder.encode(&pixels, force, bitrate, fps)?;
                if tx.blocking_send((epoch, frame)).is_err() {
                    break;
                }
            }
            Ok(())
        };
        if let Err(e) = encode() {
            eprintln!("motion encoder: {e}");
        }
    });
    Ok(requests)
}
