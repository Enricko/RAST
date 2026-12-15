//! Custom RAST App Package builder (`source = 'local'`).

use std::path::Path;

use base64::Engine;
use sha2::{Digest, Sha256};

use super::{containers, deploy, resolve_project_dir, SandboxProject};
use crate::{
    auth::AuthUser,
    db::now_ms,
    error::{AppError, AppResult},
    packages::{
        manifest::{self, AppSpec, AppWindow, Manifest, Publisher, WindowSize},
        store::{self, NewVersion},
    },
    state::AppState,
};

pub async fn package_as_rast_app(
    state: &AppState,
    user: &AuthUser,
    project: &SandboxProject,
    version_override: Option<&str>,
) -> AppResult<serde_json::Value> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "only administrators can install custom RAST packages",
        ));
    }
    // The live release when it is pages only (they are built); else the
    // project's folder as it is.
    let live = match project.live_release {
        Some(number) => deploy::release(&state.db, &project.id, number).await?,
        None => None,
    };
    let src_root = match live {
        Some(live) if live.mode == "static" && live.files => {
            containers::release_dir(&state.config.data_dir, &project.id, live.number)
                .join("app")
                .join(&live.public_dir)
        }
        _ => {
            let dir = resolve_project_dir(state, project).await?;
            match project.public_dir.as_str() {
                "" => match super::plan::built_dir(&dir) {
                    Some(built) if !dir.join("index.html").is_file() => dir.join(built),
                    _ => dir,
                },
                chosen => dir.join(chosen),
            }
        }
    };

    if !src_root.join("index.html").is_file() {
        return Err(AppError::bad_request(
            "packaging as a RAST web app requires an index.html in the project root (deploy it first: the pages its build makes are packaged)",
        ));
    }

    let pkg_id = format!("custom-{}", project.slug);
    let app_id = project.slug.clone();
    let existing = store::versions(&state.db, Some(&pkg_id)).await?;
    let version = match version_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => v.to_string(),
        None => format!("1.0.{}", existing.len()),
    };

    let install_dir = state
        .config
        .packages_dir()
        .join("runtimes")
        .join(&pkg_id)
        .join(&version);
    if install_dir.exists() {
        let _ = std::fs::remove_dir_all(&install_dir);
    }
    let web_dir = install_dir.join("web");
    std::fs::create_dir_all(&web_dir)
        .map_err(|e| AppError::internal(format!("cannot create package dir: {e}")))?;

    let mut total_bytes: u64 = 0;
    copy_web_tree(&src_root, &web_dir, &mut total_bytes)?;

    let initial = project
        .name
        .chars()
        .find(|c| c.is_ascii_alphanumeric())
        .unwrap_or('A')
        .to_ascii_uppercase();
    let hue = (Sha256::digest(project.slug.as_bytes())[0] as u32 * 360) / 256;
    let icon_svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\">\
         <rect x=\"2.5\" y=\"2.5\" width=\"19\" height=\"19\" rx=\"5\" fill=\"hsl({hue},62%,46%)\"/>\
         <text x=\"12\" y=\"16\" text-anchor=\"middle\" font-family=\"system-ui,sans-serif\" font-size=\"11\" font-weight=\"700\" fill=\"#fff\">{initial}</text>\
         </svg>"
    );
    std::fs::write(install_dir.join("icon.svg"), icon_svg.as_bytes())
        .map_err(|e| AppError::internal(format!("cannot write icon.svg: {e}")))?;

    let icon_b64 = base64::engine::general_purpose::STANDARD.encode(icon_svg.as_bytes());
    let manifest = Manifest {
        schema_version: manifest::SCHEMA_VERSION,
        kind: manifest::MANIFEST_KIND.into(),
        id: pkg_id.clone(),
        package_type: "app".into(),
        name: project.name.clone(),
        version: version.clone(),
        revision: 1,
        channel: Some("custom".into()),
        min_rast_version: None,
        description: format!(
            "Custom RAST web app packaged from Web Apps ({}).",
            project.folder
        ),
        homepage: None,
        license: Some("Custom".into()),
        icon: Some(manifest::PackageIcon {
            media_type: "image/svg+xml".into(),
            data: icon_b64,
            attribution: None,
        }),
        publisher: Publisher {
            id: format!("local:{}", user.username),
            name: if user.display_name.trim().is_empty() {
                user.username.clone()
            } else {
                user.display_name.clone()
            },
            url: None,
        },
        release_date: Some(chrono::Utc::now().to_rfc3339()),
        notes: Some(format!("Built locally from {}", project.folder)),
        artifacts: Vec::new(),
        runtime: Default::default(),
        app: Some(AppSpec {
            id: app_id.clone(),
            window: AppWindow {
                entry: "web/index.html".into(),
                styles: Vec::new(),
                sdk: 1,
                singleton: true,
                admin_only: false,
                default_size: Some(WindowSize { w: 1120, h: 740 }),
                min_size: Some(WindowSize { w: 420, h: 320 }),
                opens: Vec::new(),
                widgets: Vec::new(),
                web_app_tabs: Vec::new(),
            },
            server: None,
        }),
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| AppError::internal(format!("manifest serialize failed: {e}")))?;
    let sha256 = hex::encode(Sha256::digest(&manifest_bytes));
    std::fs::write(install_dir.join("manifest.json"), &manifest_bytes)
        .map_err(|e| AppError::internal(format!("cannot write manifest.json: {e}")))?;

    let current_link = state
        .config
        .packages_dir()
        .join("runtimes")
        .join(&pkg_id)
        .join("current");
    let _ = std::fs::remove_file(&current_link);
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(&install_dir, &current_link);

    store::record_install(
        &state.db,
        NewVersion {
            manifest: &manifest,
            source: "local",
            source_repo: None,
            target: "any",
            artifact_url: "local://sandbox-studio",
            artifact_sha256: &sha256,
            release_tag: None,
            install_path: &install_dir.display().to_string(),
            size_bytes: total_bytes,
            check_output: "packaged by Web Apps",
            installed_by: &user.username,
            installed_at: None,
        },
    )
    .await?;
    store::set_default(&state.db, &pkg_id, Some(&version)).await?;

    sqlx::query("UPDATE sandbox_projects SET package_id = ?, updated_at = ? WHERE id = ?")
        .bind(&pkg_id)
        .bind(now_ms())
        .bind(&project.id)
        .execute(&state.db)
        .await?;

    state.apps.sync(state).await;
    state.events.publish(
        "package.changed",
        serde_json::json!({ "packageId": pkg_id, "version": version, "action": "install" }),
    );

    Ok(serde_json::json!({
        "packageId": pkg_id,
        "appId": app_id,
        "version": version,
        "sizeBytes": total_bytes,
    }))
}

fn copy_web_tree(src: &Path, dst: &Path, total: &mut u64) -> AppResult<()> {
    const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
    let entries = std::fs::read_dir(src)
        .map_err(|e| AppError::internal(format!("cannot read {}: {e}", src.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| AppError::internal(format!("read_dir entry: {e}")))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            "node_modules" | ".git" | ".next" | ".cache" | "target" | "__pycache__"
        ) {
            continue;
        }
        let path = entry.path();
        let meta = entry
            .metadata()
            .map_err(|e| AppError::internal(format!("metadata {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let out = dst.join(&name);
        if meta.is_dir() {
            std::fs::create_dir_all(&out)
                .map_err(|e| AppError::internal(format!("mkdir {}: {e}", out.display())))?;
            copy_web_tree(&path, &out, total)?;
        } else if meta.is_file() {
            *total = total.saturating_add(meta.len());
            if *total > MAX_PACKAGE_BYTES {
                return Err(AppError::bad_request(
                    "packaged web app exceeds the 128 MiB limit",
                ));
            }
            std::fs::copy(&path, &out)
                .map_err(|e| AppError::internal(format!("copy {}: {e}", path.display())))?;
        }
    }
    Ok(())
}
