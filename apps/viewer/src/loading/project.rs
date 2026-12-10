use std::path::{Path, PathBuf};

use anyhow::Context;
use assets::{Project, ProjectError, RecentProjects};
use tracing::{debug, info, warn};

pub(super) fn open_launch_project(
    requested: Option<&Path>,
    recent_path: Option<&Path>,
) -> anyhow::Result<Option<Project>> {
    let mut recent = recent_path.map(RecentProjects::load).unwrap_or_default();
    let project = match requested {
        Some(path) => {
            Some(Project::open(path).with_context(|| format!("opening {}", path.display()))?)
        }
        None => open_default(&recent),
    };
    match &project {
        Some(project) => {
            info!(title = project.title(), root = %project.root().display(), "opened project");
            recent.record(project.root().to_owned());
            if let Some(path) = recent_path
                && let Err(error) = recent.save(path)
            {
                warn!(path = %path.display(), %error, "couldn't save recent projects");
            }
        }
        None => debug!("no project is open"),
    }
    Ok(project)
}

fn open_default(recent: &RecentProjects) -> Option<Project> {
    let folder = default_folder(recent)?;
    match Project::open(&folder) {
        Ok(project) => Some(project),
        Err(error @ (ProjectError::Missing { .. } | ProjectError::NoManifest { .. })) => {
            info!(%error, "the default project isn't available");
            None
        }
        Err(error) => {
            warn!(%error, "couldn't open the default project");
            None
        }
    }
}

#[cfg(debug_assertions)]
fn default_folder(_recent: &RecentProjects) -> Option<PathBuf> {
    Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lib"))
}

#[cfg(not(debug_assertions))]
fn default_folder(recent: &RecentProjects) -> Option<PathBuf> {
    recent.most_recent().map(Path::to_owned)
}
