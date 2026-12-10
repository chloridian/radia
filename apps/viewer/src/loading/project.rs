use std::path::Path;

use anyhow::Context;
use assets::{Project, ProjectError, RecentProjects};
use tracing::{debug, info, warn};

pub(super) fn open_launch_project(
    requested: Option<&Path>,
    recent_path: Option<&Path>,
) -> anyhow::Result<(Option<Project>, RecentProjects)> {
    let mut recent = recent_path.map(RecentProjects::load).unwrap_or_default();
    let project = match requested {
        Some(path) => {
            Some(Project::open(path).with_context(|| format!("opening {}", path.display()))?)
        }
        None => open_most_recent(&recent),
    };
    match &project {
        Some(project) => {
            info!(title = project.title(), root = %project.root().display(), "opened project");
            recent.record(project.root().to_owned());
            save_recent(&recent, recent_path);
        }
        None => debug!("no project is open"),
    }
    Ok((project, recent))
}

pub(super) fn save_recent(recent: &RecentProjects, path: Option<&Path>) {
    if let Some(path) = path
        && let Err(error) = recent.save(path)
    {
        warn!(path = %path.display(), %error, "couldn't save recent projects");
    }
}

fn open_most_recent(recent: &RecentProjects) -> Option<Project> {
    let folder = recent.most_recent()?;
    match Project::open(folder) {
        Ok(project) => Some(project),
        Err(error @ (ProjectError::Missing { .. } | ProjectError::NoManifest { .. })) => {
            info!(%error, "the most recent project isn't available");
            None
        }
        Err(error) => {
            warn!(%error, "couldn't open the most recent project");
            None
        }
    }
}
