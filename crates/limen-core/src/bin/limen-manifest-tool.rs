use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ed25519_dalek::SigningKey;
use limen_core::{
    RuntimeManifest, RuntimeManifestSignature, decode_manifest_public_key,
    encode_manifest_public_key,
};
use rand_core::OsRng;
use std::{fs, path::PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "limen-manifest-tool",
    about = "Sign and verify Limen runtime manifests"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign the exact bytes of a staged runtime manifest.
    Sign {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        #[arg(long)]
        key_id: String,
        /// Environment variable containing base64-encoded 32-byte Ed25519 seed.
        #[arg(long, default_value = "LIMEN_RUNTIME_MANIFEST_SIGNING_KEY")]
        key_env: String,
    },
    /// Verify a detached manifest signature before interpreting the manifest.
    Verify {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        #[arg(long)]
        public_key: PathBuf,
        #[arg(long)]
        key_id: String,
    },
    /// Parse and validate manifest structure without probing its artifacts.
    Validate {
        #[arg(long)]
        manifest: PathBuf,
    },
    /// Create a recoverable development key pair if neither target exists.
    GenerateDevelopmentKey {
        #[arg(long)]
        secret: PathBuf,
        #[arg(long)]
        public: PathBuf,
    },
    /// Print the public half of an environment-provided signing key.
    PublicKey {
        #[arg(long, default_value = "LIMEN_RUNTIME_MANIFEST_SIGNING_KEY")]
        key_env: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Sign {
            manifest,
            signature,
            key_id,
            key_env,
        } => sign(&manifest, &signature, &key_id, &key_env),
        Command::Verify {
            manifest,
            signature,
            public_key,
            key_id,
        } => verify(&manifest, &signature, &public_key, &key_id),
        Command::Validate { manifest } => validate(&manifest),
        Command::GenerateDevelopmentKey { secret, public } => {
            generate_development_key(&secret, &public)
        }
        Command::PublicKey { key_env } => print_public_key(&key_env),
    }
}

fn validate(manifest: &PathBuf) -> Result<()> {
    let source = fs::read_to_string(manifest)
        .with_context(|| format!("could not read runtime manifest {}", manifest.display()))?;
    RuntimeManifest::from_toml(&source)?;
    Ok(())
}

fn print_public_key(key_env: &str) -> Result<()> {
    let encoded = std::env::var(key_env)
        .with_context(|| format!("missing required signing key environment variable {key_env}"))?;
    println!(
        "{}",
        encode_manifest_public_key(&signing_key(&encoded)?.verifying_key())
    );
    Ok(())
}

fn sign(manifest: &PathBuf, signature: &PathBuf, key_id: &str, key_env: &str) -> Result<()> {
    if key_id.trim().is_empty() {
        bail!("runtime-manifest signing key ID cannot be empty");
    }
    let encoded = std::env::var(key_env)
        .with_context(|| format!("missing required signing key environment variable {key_env}"))?;
    let key = signing_key(&encoded)?;
    let manifest_bytes = fs::read(manifest)
        .with_context(|| format!("could not read runtime manifest {}", manifest.display()))?;
    let envelope = RuntimeManifestSignature::sign(&manifest_bytes, key_id, &key);
    let contents = envelope.to_toml()?;
    write_new_or_replace(signature, contents.as_bytes(), 0o644)
}

fn verify(
    manifest: &PathBuf,
    signature: &PathBuf,
    public_key: &PathBuf,
    key_id: &str,
) -> Result<()> {
    let manifest_bytes = fs::read(manifest)
        .with_context(|| format!("could not read runtime manifest {}", manifest.display()))?;
    let source = fs::read_to_string(signature)
        .with_context(|| format!("could not read runtime signature {}", signature.display()))?;
    let envelope = RuntimeManifestSignature::from_toml(&source)?;
    let public_source = fs::read_to_string(public_key)
        .with_context(|| format!("could not read runtime public key {}", public_key.display()))?;
    let key = decode_manifest_public_key(&public_source)?;
    envelope.verify(&manifest_bytes, key_id, &key)?;
    Ok(())
}

fn generate_development_key(secret: &PathBuf, public: &PathBuf) -> Result<()> {
    if secret.exists() || public.exists() {
        if !(secret.is_file() && public.is_file()) {
            bail!("development key targets must both be regular files when either exists");
        }
        let key = signing_key(&fs::read_to_string(secret)?)?;
        let expected_public = encode_manifest_public_key(&key.verifying_key());
        let observed_public = fs::read_to_string(public)?;
        if observed_public.trim() != expected_public {
            bail!("development runtime-manifest public key does not match its private key");
        }
        // A reused local key may have been created by an older build or copied
        // with looser permissions. Keep the development path recoverable, but
        // never leave its signing seed readable by another local account.
        set_mode(secret, 0o600)?;
        return Ok(());
    }
    let parent = secret
        .parent()
        .context("development runtime-manifest secret has no parent directory")?;
    fs::create_dir_all(parent)?;
    let public_parent = public
        .parent()
        .context("development runtime-manifest public key has no parent directory")?;
    fs::create_dir_all(public_parent)?;
    let key = SigningKey::generate(&mut OsRng);
    let secret_contents =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key.to_bytes());
    let public_contents = encode_manifest_public_key(&key.verifying_key());
    write_new_or_replace(secret, format!("{secret_contents}\n").as_bytes(), 0o600)?;
    if let Err(error) =
        write_new_or_replace(public, format!("{public_contents}\n").as_bytes(), 0o644)
    {
        let _ = fs::remove_file(secret);
        return Err(error);
    }
    Ok(())
}

fn signing_key(encoded: &str) -> Result<SigningKey> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .context("runtime-manifest signing key is not base64")?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("runtime-manifest signing key must be exactly 32 bytes"))?;
    Ok(SigningKey::from_bytes(&bytes))
}

fn write_new_or_replace(path: &PathBuf, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .context("output file has no parent directory")?;
    fs::create_dir_all(parent)?;
    let temporary = tempfile::NamedTempFile::new_in(parent)?;
    set_mode(temporary.path(), mode)?;
    fs::write(temporary.path(), bytes)?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn set_mode(path: &std::path::Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}
