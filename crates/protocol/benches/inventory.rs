use std::{fmt::Write, hint::black_box};

use divan::counter::{BytesCount, ItemsCount};
use protocol::inventory::decode_ais_children;
use uuid::Uuid;

const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_FOLDER_CHILDREN: usize = 100_000;

fn large_ais_response(root: Uuid, owner: Uuid) -> (Vec<u8>, usize) {
    let mut xml = String::with_capacity(MAX_RESPONSE_BYTES);
    let _ = write!(
        xml,
        "<llsd><map><key>agent_id</key><uuid>{owner}</uuid><key>category_id</key><uuid>{root}</uuid><key>name</key><string>root</string><key>version</key><integer>1</integer><key>_embedded</key><map><key>categories</key><map/><key>links</key><map/><key>items</key><map>"
    );
    let suffix = "</map></map></map></llsd>";
    let mut item_entry = String::with_capacity(512);
    let mut count = 0usize;
    while count < MAX_FOLDER_CHILDREN {
        item_entry.clear();
        let item_id = Uuid::from_u128(100 + count as u128);
        let _ = write!(
            item_entry,
            "<key>{item_id}</key><map><key>item_id</key><uuid>{item_id}</uuid><key>agent_id</key><uuid>{owner}</uuid><key>parent_id</key><uuid>{root}</uuid><key>created_at</key><integer>1700000000</integer><key>name</key><string>item</string><key>desc</key><string>desc</string><key>type</key><integer>7</integer><key>inv_type</key><integer>7</integer></map>"
        );
        if xml.len() + item_entry.len() + suffix.len() > MAX_RESPONSE_BYTES {
            break;
        }
        xml.push_str(&item_entry);
        count += 1;
    }
    xml.push_str(suffix);
    (xml.into_bytes(), count)
}

#[divan::bench]
fn inventory_decode_large(bencher: divan::Bencher) {
    let owner = Uuid::from_u128(1);
    let root = Uuid::from_u128(2);
    let (wire, item_count) = large_ais_response(root, owner);
    let decoded = decode_ais_children(&wire, root, owner).expect("large AIS response decodes");
    assert_eq!(decoded.children.as_ref().map(Vec::len), Some(item_count));
    bencher
        .counter(BytesCount::new(wire.len()))
        .counter(ItemsCount::new(item_count))
        .bench(|| black_box(decode_ais_children(black_box(wire.as_slice()), root, owner).expect("decode large AIS response")));
}
