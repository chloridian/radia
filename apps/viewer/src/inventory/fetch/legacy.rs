use inventory::{CategoryKey, InventoryChild, InventoryOwner, Item, ServerVersion};
use llsd::{Map, Value};
use network::capabilities::{CapabilityUrl, Client};
use protocol::inventory::{
    DecodeError, FolderDescendents, RequestedFolder, decode_fetch_inventory_descendents2, decode_fetch_inventory2,
    decode_fetch_lib_descendents2,
};
use tokio::task;
use uuid::Uuid;

use super::{
    FolderFetch, FolderFetchProvenance, InventoryFetchError, MAX_FETCH_RESPONSE_BYTES, MAX_LEGACY_BATCH, RequestFailure,
    classify_request_error,
    decode::{to_category_with_scope, to_item, to_item_with_scope},
};

pub(super) async fn fetch_batch(
    client: &Client,
    capability: &CapabilityUrl,
    folders: &[CategoryKey],
    is_library: bool,
) -> Result<Vec<FolderFetch>, RequestFailure> {
    if folders.is_empty() || folders.len() > MAX_LEGACY_BATCH {
        return Err(RequestFailure::Failed);
    }
    let requested =
        folders.iter().map(|folder| RequestedFolder { id: folder.id().uuid(), owner_id: folder.owner().id() }).collect::<Vec<_>>();
    let response = client
        .post_bytes_with_response_limit(capability, &folder_request(folders), MAX_FETCH_RESPONSE_BYTES)
        .await
        .map_err(classify_request_error)?;
    let decoded = task::spawn_blocking(move || {
        if is_library {
            decode_fetch_lib_descendents2(&response, &requested)
        } else {
            decode_fetch_inventory_descendents2(&response, &requested)
        }
    })
    .await
    .map_err(|_| RequestFailure::InvalidResponse(DecodeError::UnexpectedStructure("legacy folder decode task")))?
    .map_err(classify_decode_error)?;
    decoded
        .into_iter()
        .zip(folders.iter().copied())
        .map(|(folder, key)| {
            to_folder_fetch(folder, key, is_library).map_err(|error| match error {
                InventoryFetchError::InvalidResponse(decode) => RequestFailure::InvalidResponse(decode),
                InventoryFetchError::FolderTooLarge => RequestFailure::FolderTooLarge,
                _ => RequestFailure::InvalidResponse(DecodeError::UnexpectedStructure("legacy folder decode")),
            })
        })
        .collect()
}

pub(crate) async fn fetch_items(
    client: &Client,
    capability: &CapabilityUrl,
    owner: InventoryOwner,
    item_ids: &[Uuid],
) -> Result<Vec<Item>, InventoryFetchError> {
    let mut items = Vec::with_capacity(item_ids.len());
    for batch in item_ids.chunks(MAX_LEGACY_BATCH) {
        let response = client
            .post_bytes_with_response_limit(capability, &item_request(batch), MAX_FETCH_RESPONSE_BYTES)
            .await
            .map_err(map_request_error)?;
        let batch_ids = batch.to_vec();
        let owner_id = owner.id();
        let decoded = task::spawn_blocking(move || decode_fetch_inventory2(&response, owner_id, &batch_ids))
            .await
            .map_err(|_| InventoryFetchError::InvalidResponse(DecodeError::UnexpectedStructure("legacy item decode task")))?
            .map_err(map_decode_error)?;
        for item in decoded {
            let parent = item.parent_id.ok_or(InventoryFetchError::InvalidResponse(DecodeError::ParentMismatch))?;
            items.push(to_item(&item, owner, CategoryKey::new(owner, utils::FolderId::new(parent)))?);
        }
    }
    Ok(items)
}

fn to_folder_fetch(folder: FolderDescendents, key: CategoryKey, is_library: bool) -> Result<FolderFetch, InventoryFetchError> {
    let mut children = Vec::with_capacity(folder.direct_categories.len().saturating_add(folder.direct_items.len()));
    for category in &folder.direct_categories {
        children.push(InventoryChild::Category(to_category_with_scope(category, key.owner(), Some(key), is_library)?));
    }
    for item in &folder.direct_items {
        children.push(InventoryChild::Item(to_item_with_scope(item, key.owner(), key, is_library)?));
    }
    let descendent_count = Some(folder.descendent_count);
    Ok(FolderFetch {
        folder: key,
        version: ServerVersion::from_raw(folder.version),
        descendent_count,
        children,
        provenance: FolderFetchProvenance::Untracked,
    })
}

fn folder_request(folders: &[CategoryKey]) -> Value {
    Value::Map(Map::from([("folders".into(), Value::Array(folders.iter().map(|folder| folder_request_entry(*folder)).collect()))]))
}

fn folder_request_entry(folder: CategoryKey) -> Value {
    Value::Map(Map::from([
        ("folder_id".into(), Value::Uuid(folder.id().uuid())),
        ("owner_id".into(), Value::Uuid(folder.owner().id())),
        ("sort_order".into(), Value::Integer(0)),
        ("fetch_folders".into(), Value::Boolean(true)),
        ("fetch_items".into(), Value::Boolean(true)),
    ]))
}

fn item_request(item_ids: &[Uuid]) -> Value {
    Value::Map(Map::from([(
        "items".into(),
        Value::Array(item_ids.iter().copied().map(|item_id| Value::Map(Map::from([("item_id".into(), Value::Uuid(item_id))]))).collect()),
    )]))
}

fn classify_decode_error(error: DecodeError) -> RequestFailure {
    match error {
        DecodeError::TooLarge => RequestFailure::FolderTooLarge,
        other => RequestFailure::InvalidResponse(other),
    }
}

fn map_decode_error(error: DecodeError) -> InventoryFetchError {
    match error {
        DecodeError::TooLarge => InventoryFetchError::FolderTooLarge,
        other => InventoryFetchError::InvalidResponse(other),
    }
}

fn map_request_error(error: network::Error) -> InventoryFetchError {
    match classify_request_error(error) {
        RequestFailure::Cancelled => InventoryFetchError::Cancelled,
        RequestFailure::FolderTooLarge => InventoryFetchError::FolderTooLarge,
        RequestFailure::InvalidResponse(decode) => InventoryFetchError::InvalidResponse(decode),
        RequestFailure::Transient { cause, .. } => InventoryFetchError::RetryExhausted(cause),
        RequestFailure::Forbidden => InventoryFetchError::HttpStatus(403),
        RequestFailure::Missing(status) | RequestFailure::HttpStatus(status) => InventoryFetchError::HttpStatus(status),
        RequestFailure::Failed => InventoryFetchError::RequestFailed,
    }
}
