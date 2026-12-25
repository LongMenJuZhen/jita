use jita_core::coordinator::{CoordinatorClient, HealthReply, HeartbeatReply, PoolNodesReply};
use jita_core::profile::{self, Profile};
#[cfg(any(target_os = "android", target_os = "ios"))]
use tauri::Manager;

#[tauri::command]
fn load_profile() -> Result<Profile, String> {
    profile::load().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_profile(profile: Profile) -> Result<String, String> {
    let path = profile::save(&profile).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[tauri::command]
fn profile_path() -> String {
    profile::profile_path().display().to_string()
}

#[tauri::command]
fn coordinator_health(profile: Profile) -> Result<HealthReply, String> {
    CoordinatorClient::new(&profile)
        .and_then(|client| client.health())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn node_heartbeat(profile: Profile) -> Result<HeartbeatReply, String> {
    CoordinatorClient::new(&profile)
        .and_then(|client| client.heartbeat(&profile.node.name))
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn pool_nodes(profile: Profile) -> Result<PoolNodesReply, String> {
    CoordinatorClient::new(&profile)
        .and_then(|client| client.nodes())
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            if let Ok(dir) = app.path().app_config_dir() {
                profile::set_config_dir(dir);
            }
            let _ = app;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_profile,
            save_profile,
            profile_path,
            coordinator_health,
            node_heartbeat,
            pool_nodes,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
