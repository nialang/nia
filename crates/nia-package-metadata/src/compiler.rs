// SPDX-License-Identifier: GPL-3.0-or-later
//! Running compiler identity for same-build package and action records.

#[cfg(test)]
pub(crate) static IMAGE_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// BLAKE3 of the running compiler executable.
pub fn compiler_image_digest() -> Result<blake3::Hash, String> {
    static DIGEST: std::sync::LazyLock<Result<blake3::Hash, String>> =
        std::sync::LazyLock::new(read_image);
    DIGEST.clone()
}

fn read_image() -> Result<blake3::Hash, String> {
    // On Linux, opening the running image directly also survives an
    // atomic replacement or unlink of the executable during compilation.
    #[cfg(target_os = "linux")]
    let path = std::path::PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    #[cfg(test)]
    IMAGE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut image = std::fs::File::open(&path)
        .map_err(|error| format!("cannot open compiler image {}: {error}", path.display()))?;
    let mut hash = blake3::Hasher::new();
    hash.update_reader(&mut image)
        .map_err(|error| format!("cannot read compiler image {}: {error}", path.display()))?;
    Ok(hash.finalize())
}
