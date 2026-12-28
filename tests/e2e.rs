use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::write::ZlibEncoder;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn interrupt_stops_private_provider_and_preserves_output() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        let directory = TestDirectory::new();
        let output = directory.create_directory("out");
        let source = directory.path.join("photo.png");
        fs::write(&source, compressible_png()).unwrap();
        fs::write(output.join("photo.png"), b"previous").unwrap();
        let provider = directory.path.join("optipng");
        let ready = directory.path.join("ready");
        fs::write(
            &provider,
            r#"#!/bin/sh
if [ "$1" = "-help" ]; then echo "optipng [options] -strip"; exit 0; fi
echo $$ > "$READY"
exec sleep 10
"#,
        )
        .unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_imglean"))
            .process_group(0)
            .env("READY", &ready)
            .args(["--provider", "optipng"])
            .arg(provider)
            .arg("--output")
            .arg(&output)
            .arg(source)
            .spawn()
            .unwrap();
        let start = Instant::now();
        let pid = loop {
            if let Ok(pid) = fs::read_to_string(&ready)
                && let Ok(pid) = pid.trim().parse::<i32>()
            {
                break pid;
            }
            if start.elapsed() >= Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("provider failed to start");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: child leads a private, unreaped controller group. Signal zero only queries
        // whether the provider PID still exists after cleanup.
        assert_eq!(unsafe { libc::killpg(child.id() as i32, signal) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(128 + signal));
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert_eq!(fs::read(output.join("photo.png")).unwrap(), b"previous");
        assert_eq!(fs::read_dir(output).unwrap().count(), 1);
    }
}

#[test]
fn complete_worker_race_publishes_a_smaller_valid_result() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("photo.png");
    let source_bytes = compressible_png();
    fs::write(&source, &source_bytes).unwrap();
    let before = fs::metadata(&source).unwrap();

    let result = run(&output_directory, &[&source]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    let destination = output_directory.join("photo.png");
    let output_bytes = fs::read(&destination).unwrap();
    assert!(output_bytes.len() < source_bytes.len());
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    let after = fs::metadata(&source).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert!(stdout(&result).contains("photo.png\n"));
    assert!(stdout(&result).contains("-> "));
    assert!(stdout(&result).contains("winner; saved"));
    assert!(stderr(&result).contains("Summary: 1 succeeded"));
    assert_eq!(fs::read_dir(&output_directory).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn discovery_probes_an_incompatible_executable_only_once() {
    use std::os::unix::fs::PermissionsExt;
    let directory = TestDirectory::new();
    let source = directory.path.join("photo.png");
    fs::write(&source, compressible_png()).unwrap();
    let provider = directory.path.join("pngquant");
    let log = directory.path.join("probes");
    fs::write(
        &provider,
        r#"#!/bin/sh
echo probe >> "$PROBE_LOG"
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .env("PROBE_LOG", &log)
        .env(
            "PATH",
            std::env::join_paths([&directory.path, &directory.path]).unwrap(),
        )
        .args(["--check", "--quality", "80"])
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(4), "{}", stderr(&result));
    assert_eq!(fs::read_to_string(log).unwrap(), "probe\n");
}

#[test]
fn check_reports_available_reductions_without_publishing() {
    let directory = TestDirectory::new();
    let source = directory.path.join("photo.png");
    let source_bytes = compressible_png();
    fs::write(&source, &source_bytes).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--check")
        .arg(&source)
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(4), "{}", stderr(&result));
    assert!(stdout(&result).contains("winner; saved"));
    assert!(!stdout(&result).contains("     output"));
    assert!(stderr(&result).contains("1 optimization available"));
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    assert_eq!(fs::read_dir(&directory.path).unwrap().count(), 1);
}

#[test]
fn check_succeeds_when_no_enabled_strategy_can_reduce_the_input() {
    let directory = TestDirectory::new();
    let source = directory.path.join("photo.png");
    fs::write(&source, compressible_png()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_imglean"));
    command.arg("--check");
    for strategy in ["oxipng-libdeflate", "oxipng-zopfli", "optipng", "pngquant"] {
        command.arg("--disable-strategy").arg(strategy);
    }
    let result = command.arg(&source).output().unwrap();

    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert!(stdout(&result).contains("-> baseline"));
    assert_eq!(stderr(&result), "Summary: 1 checked\n");
    assert_eq!(fs::read_dir(&directory.path).unwrap().count(), 1);
}

#[test]
fn bundled_optipng_accepts_palette_histograms() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("histogram.png");
    let bytes = include_bytes!("corpus/png/v2/accepted/indexed-histogram.png");
    fs::write(&source, bytes).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .args([
            "--disable-strategy",
            "oxipng-libdeflate",
            "--disable-strategy",
            "oxipng-zopfli",
            "--disable-strategy",
            "pngquant",
            "--require-strategy",
            "optipng",
            "--output",
        ])
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert!(
        stdout(&result)
            .lines()
            .any(|line| line.contains("optipng") && line.contains(" bytes")),
        "{}",
        stdout(&result)
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert!(output_directory.join("histogram.png").is_file());
}

#[test]
fn bundled_jpeg_strategies_run_through_the_controller() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("photo.jpg");
    fs::write(
        &source,
        include_bytes!("corpus/jpeg/v1/accepted/provider-reduction.jpg"),
    )
    .unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--quality")
        .arg("80")
        .arg("--output")
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    let report = stdout(&result);
    for strategy in ["jpegtran", "mozjpeg", "jpegli"] {
        assert!(
            report.lines().any(|line| {
                line.contains(strategy) && line.contains(" bytes") && !line.contains("warning:")
            }),
            "bundled strategy did not produce a candidate: {strategy}\n{report}"
        );
    }
    assert!(output_directory.join("photo.jpg").is_file());
}

#[test]
fn bundled_webp_and_avif_strategies_run_through_the_controller() {
    for (name, source_bytes, strategies) in [
        (
            "photo.webp",
            include_bytes!("corpus/webp/v1/accepted/provider-reduction.webp").as_slice(),
            ["libwebp", "image-webp"],
        ),
        (
            "photo.avif",
            include_bytes!("corpus/avif/v1/accepted/provider-reduction.avif").as_slice(),
            ["avif-aom", "avif-rav1e"],
        ),
    ] {
        let directory = TestDirectory::new();
        let output_directory = directory.create_directory("out");
        let source = directory.path.join(name);
        fs::write(&source, source_bytes).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
            .arg("--quality")
            .arg("80")
            .arg("--output")
            .arg(&output_directory)
            .arg(&source)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
        let report = stdout(&result);
        for strategy in strategies {
            assert!(
                report.lines().any(|line| {
                    line.contains(strategy) && line.contains(" bytes") && !line.contains("warning:")
                }),
                "bundled strategy did not produce a candidate: {strategy}\n{report}"
            );
        }
        assert!(output_directory.join(name).is_file());
    }
}

#[test]
fn metadata_stripping_is_delegated_to_the_winning_strategy() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("metadata.png");
    let source_bytes = png_with_text_metadata();
    fs::write(&source, &source_bytes).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--strip-metadata")
        .arg("--disable-strategy")
        .arg("oxipng-zopfli")
        .arg("--disable-strategy")
        .arg("optipng")
        .arg("--output")
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    let candidate = fs::read(output_directory.join("metadata.png")).unwrap();
    assert!(!candidate.windows(4).any(|bytes| bytes == b"tEXt"));
    assert!(stdout(&result).contains("-> oxipng-libdeflate"));
    assert_eq!(fs::read(source).unwrap(), source_bytes);
}

#[test]
fn metadata_stripping_request_does_not_transform_the_baseline() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("metadata.png");
    let source_bytes = png_with_text_metadata();
    fs::write(&source, &source_bytes).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--strip-metadata")
        .arg("--disable-strategy")
        .arg("oxipng-libdeflate")
        .arg("--disable-strategy")
        .arg("oxipng-zopfli")
        .arg("--disable-strategy")
        .arg("optipng")
        .arg("--output")
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert_eq!(
        fs::read(output_directory.join("metadata.png")).unwrap(),
        source_bytes
    );
    assert!(stdout(&result).contains("-> baseline"));
}

#[test]
fn jpeg_baseline_uses_format_specific_registry_and_replaces_output() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("photo.JPEG");
    let source_bytes = include_bytes!("corpus/jpeg/v1/accepted/baseline.jpg");
    fs::write(&source, source_bytes).unwrap();
    fs::write(output_directory.join("photo.JPEG"), b"existing").unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--disable-strategy")
        .arg("jpegtran")
        .arg("--output")
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert_eq!(
        fs::read(output_directory.join("photo.JPEG")).unwrap(),
        source_bytes
    );
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    let report = stdout(&result);
    assert!(report.contains("-> baseline"));
    for strategy in ["jpegtran", "mozjpeg", "jpegli"] {
        assert!(report.contains(strategy), "missing registry row {strategy}");
    }
    for strategy in ["oxipng-libdeflate", "oxipng-zopfli", "optipng", "pngquant"] {
        assert!(
            !report.contains(strategy),
            "unexpected registry row {strategy}"
        );
    }
    for strategy in ["mozjpeg", "jpegli"] {
        assert!(
            report
                .lines()
                .any(|line| line.contains(strategy) && line.contains("not applicable"))
        );
    }
    assert!(
        report
            .lines()
            .any(|line| line.contains("jpegtran") && line.contains("disabled"))
    );
}

#[test]
fn invalid_source_does_not_prevent_a_later_valid_input() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let invalid = directory.path.join("bad.png");
    let valid = directory.path.join("good.png");
    fs::write(&invalid, b"not a PNG").unwrap();
    fs::write(&valid, compressible_png()).unwrap();
    fs::write(output_directory.join("bad.png"), b"existing").unwrap();

    let result = run(&output_directory, &[&invalid, &valid]);
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        fs::read(output_directory.join("bad.png")).unwrap(),
        b"existing"
    );
    assert!(output_directory.join("good.png").exists());
    assert!(stdout(&result).contains("bad.png\n"));
    assert!(stdout(&result).contains("oxipng-libdeflate        not run"));
    assert!(stdout(&result).contains("  !! failed"));
    assert!(stdout(&result).contains("good.png\n"));
    assert!(stderr(&result).contains("Summary: 1 succeeded, 1 failed"));
}

#[test]
fn existing_destinations_are_replaced() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let first = directory.path.join("first.png");
    let second = directory.path.join("second.png");
    fs::write(&first, compressible_png()).unwrap();
    fs::write(&second, compressible_png()).unwrap();
    fs::write(output_directory.join("first.png"), b"existing").unwrap();

    let result = run(&output_directory, &[&first, &second]);
    assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
    assert_ne!(
        fs::read(output_directory.join("first.png")).unwrap(),
        b"existing"
    );
    assert!(output_directory.join("second.png").exists());
}

#[test]
fn non_regular_destination_aborts_the_complete_batch() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let first = directory.path.join("first.png");
    let second = directory.path.join("second.png");
    fs::write(&first, compressible_png()).unwrap();
    fs::write(&second, compressible_png()).unwrap();
    fs::create_dir(output_directory.join("first.png")).unwrap();

    let result = run(&output_directory, &[&first, &second]);
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(output_directory.join("first.png").is_dir());
    assert!(!output_directory.join("second.png").exists());
    assert!(stderr(&result).contains("structural preflight failed"));
}

#[test]
fn invalid_cli_uses_status_two() {
    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--unknown")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
}

#[test]
fn help_and_version_use_status_zero() {
    for argument in ["--help", "--version"] {
        let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
            .arg(argument)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0));
        assert!(!result.stdout.is_empty());
        assert!(result.stderr.is_empty());
    }
}

#[test]
fn required_missing_provider_fails_before_output_creation() {
    let directory = TestDirectory::new();
    let output_directory = directory.create_directory("out");
    let source = directory.path.join("source.png");
    fs::write(&source, compressible_png()).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--provider")
        .arg("optipng")
        .arg(directory.path.join("missing-optipng"))
        .arg("--output")
        .arg(&output_directory)
        .arg(&source)
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert_eq!(fs::read_dir(output_directory).unwrap().count(), 0);
    assert!(stderr(&result).contains("provider preflight failed"));
}

fn run(output_directory: &Path, inputs: &[&Path]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_imglean"))
        .arg("--output")
        .arg(output_directory)
        .args(inputs)
        .output()
        .unwrap()
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn compressible_png() -> Vec<u8> {
    let width = 64u32;
    let height = 64u32;
    let mut filtered = Vec::new();
    for _ in 0..height {
        filtered.push(0);
        filtered.extend(std::iter::repeat_n(0, width as usize * 4));
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &ihdr);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::none());
    encoder.write_all(&filtered).unwrap();
    push_chunk(&mut png, b"IDAT", &encoder.finish().unwrap());
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn png_with_text_metadata() -> Vec<u8> {
    let mut png = compressible_png();
    let iend = png.split_off(png.len() - 12);
    let mut metadata = b"Comment\0".to_vec();
    metadata.extend(std::iter::repeat_n(b'x', 8_192));
    push_chunk(&mut png, b"tEXt", &metadata);
    png.extend_from_slice(&iend);
    png
}

fn push_chunk(png: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    png.extend_from_slice(name);
    png.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(name);
    crc.update(data);
    png.extend_from_slice(&crc.finalize().to_be_bytes());
}

struct TestDirectory {
    path: PathBuf,
}

impl TestDirectory {
    fn new() -> Self {
        let unique = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("imglean-e2e-test-{}-{unique}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self { path }
    }

    fn create_directory(&self, name: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
