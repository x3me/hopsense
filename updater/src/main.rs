#[cfg(target_os = "macos")]
mod macos;

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    if (args.len() == 4 || (args.len() == 6 && args[4] == "--bundle"))
        && args[1] == "--verify-archive"
    {
        let verified = (|| -> anyhow::Result<()> {
            let bytes = hopsense_updater::read_bounded(
                std::path::Path::new(&args[2]),
                hopsense_updater::MAX_DOWNLOAD,
            )?;
            let sig = hopsense_updater::read_bounded(std::path::Path::new(&args[3]), 2048)?;
            hopsense_updater::verify_signature(
                &bytes,
                std::str::from_utf8(&sig)?,
                hopsense_updater::PUBLIC_KEY,
            )?;
            if args.len() == 6 {
                let mut expected =
                    hopsense_updater::BundleInfo::read(std::path::Path::new(&args[5]))?;
                let offered = expected.version.clone();
                // Packaging validates a release, not an upgrade from itself.
                expected.version = "0.0.0".into();
                let dir = tempfile::tempdir()?;
                let bundle =
                    hopsense_updater::unpack_checked(&bytes, dir.path(), &expected, &offered)?;
                hopsense_updater::check_bundle_arch(&bundle, std::env::consts::ARCH)?;
            }
            Ok(())
        })();
        if let Err(e) = verified {
            eprintln!("Update signature refused: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "--ready" {
        std::process::exit(
            if cfg!(target_os = "macos")
                && hopsense_updater::valid_public_key(hopsense_updater::PUBLIC_KEY)
            {
                0
            } else {
                1
            },
        );
    }
    if args.len() == 2 && args[1] == "--version" {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    #[cfg(target_os = "macos")]
    macos::run(args);
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!(
            "In-app installation is available on macOS only. Use the download notice on this platform."
        );
        std::process::exit(1);
    }
}
