use on_air_core::sender::airplay_mdns::CatalogDevice;
use on_air_core::sender::airplay_mdns::{
    collapse_pairs, device_from_txt, merge_owntone, skip_airplay_model,
};
use std::net::{IpAddr, Ipv4Addr};

#[test]
fn discovers_sonos_airplay_ads_but_skips_macs() {
    assert!(!skip_airplay_model("One SL", "Sonos"));
    assert!(!skip_airplay_model("One SL", ""));
    assert!(skip_airplay_model("Mac17,6", ""));
    assert!(!skip_airplay_model("AudioAccessory5,1", ""));
    assert!(!skip_airplay_model("AppleTV11,1", ""));
}

#[test]
fn sonos_airplay_pair_is_a_selectable_destination() {
    let members = [("AA", "1", "192.168.1.2"), ("BB", "0", "192.168.1.3")]
        .into_iter()
        .filter_map(|(id, leader, address)| {
            device_from_txt(
                "Bedroom._airplay._tcp.local.",
                id,
                "One SL",
                "Sonos",
                "sonos-pair",
                leader,
                "1",
                "Bedroom",
                "",
                address.parse().unwrap(),
            )
        })
        .collect();
    let listed = collapse_pairs(members);
    assert_eq!(
        listed.len(),
        1,
        "Sonos AirPlay advertisements must remain visible"
    );
    assert_eq!(listed[0].id, "AA");
    assert_eq!(listed[0].kind, "pair");
    assert_eq!(listed[0].member_count, 2);
    assert_eq!(listed[0].address, "192.168.1.2");
}

#[test]
fn stereo_homepods_collapse_to_the_group_leader() {
    let leader = device_from_txt(
        "卧室._airplay._tcp.local.",
        "EE:C7:74:A7:D8:56",
        "AudioAccessory5,1",
        "",
        "6D16C315-892F-5C17-BAF3-86FAC8096ED5+0+1AC1C9B3-97AC-41EF-97E7-8F9A4B12EEDE",
        "1",
        "1",
        "卧室",
        "",
        IpAddr::V4(Ipv4Addr::new(192, 168, 5, 14)),
    )
    .unwrap();
    let satellite = device_from_txt(
        "卧室._airplay._tcp.local.",
        "EE:47:0E:0C:4D:17",
        "AudioAccessory5,1",
        "",
        "6D16C315-892F-5C17-BAF3-86FAC8096ED5+0+1AC1C9B3-97AC-41EF-97E7-8F9A4B12EEDE",
        "0",
        "1",
        "卧室",
        "",
        IpAddr::V4(Ipv4Addr::new(192, 168, 5, 26)),
    )
    .unwrap();
    let listed = collapse_pairs(vec![satellite, leader]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "EE:C7:74:A7:D8:56");
    assert_eq!(listed[0].name, "卧室");
    assert_eq!(listed[0].kind, "pair");
    assert_eq!(listed[0].member_count, 2);
    assert!(!listed[0].needs_pair);
    assert_eq!(listed[0].address, "192.168.5.14");
}

#[test]
fn apple_tv_stays_a_solo_destination() {
    let tv = device_from_txt(
        "______ (2)._airplay._tcp.local.",
        "12:A5:AE:08:9E:85",
        "AppleTV11,1",
        "",
        "195CF346-EFDB-4E1F-B69C-B2CED0F5E36C",
        "1",
        "1",
        "",
        "",
        IpAddr::V4(Ipv4Addr::new(192, 168, 5, 11)),
    )
    .unwrap();
    assert_eq!(tv.name, "Apple TV");
    let listed = collapse_pairs(vec![tv]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Apple TV");
    assert_eq!(listed[0].kind, "solo");
    assert!(!listed[0].needs_pair);
}

#[test]
fn owntone_catalog_merges_case_and_spacing_variants_without_losing_the_address() {
    let mut mdns = vec![CatalogDevice {
        id: "AA:BB".into(),
        name: "Living   Room".into(),
        needs_pair: false,
        paired: true,
        kind: "solo",
        member_count: 1,
        address: "192.168.5.14".into(),
    }];
    merge_owntone(
        &mut mdns,
        vec![CatalogDevice {
            id: "42".into(),
            name: "living room".into(),
            needs_pair: true,
            paired: false,
            kind: "solo",
            member_count: 1,
            address: String::new(),
        }],
    );

    assert_eq!(mdns.len(), 1);
    assert_eq!(mdns[0].id, "42");
    assert_eq!(mdns[0].address, "192.168.5.14");
    assert!(mdns[0].needs_pair);
    assert!(!mdns[0].paired);
}

#[test]
fn a_homepod_pair_with_two_advertised_leaders_selects_a_stable_destination() {
    let make = |id: &str, address: &str| {
        device_from_txt(
            "Bedroom._airplay._tcp.local.",
            id,
            "AudioAccessory5,1",
            "",
            "PAIR+session",
            "1",
            "1",
            "Bedroom",
            "",
            address.parse().unwrap(),
        )
        .unwrap()
    };
    let a = make("AA:00", "192.168.1.2");
    let b = make("BB:00", "192.168.1.3");
    assert_eq!(
        collapse_pairs(vec![a.clone(), b.clone()]),
        collapse_pairs(vec![b, a]),
        "mDNS response ordering must not switch the target speaker"
    );
}

#[test]
fn permanent_stereo_identity_survives_different_playback_groups() {
    let mut a = device_from_txt(
        "Bedroom._airplay._tcp.local.",
        "AA",
        "AudioAccessory5,1",
        "",
        "session-a",
        "1",
        "1",
        "Bedroom",
        "",
        "192.168.1.2".parse().unwrap(),
    )
    .unwrap();
    let mut b = device_from_txt(
        "Bedroom (2)._airplay._tcp.local.",
        "BB",
        "AudioAccessory5,1",
        "",
        "session-b",
        "1",
        "1",
        "Bedroom",
        "",
        "192.168.1.3".parse().unwrap(),
    )
    .unwrap();
    a.stereo_group = "stereo-id".into();
    b.stereo_group = "STEREO-ID".into();
    let listed = collapse_pairs(vec![b, a.clone()]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, "pair");
    assert_eq!(listed[0].member_count, 2);
    assert_eq!(listed[0].id, "AA");
    assert_eq!(
        collapse_pairs(vec![a]),
        listed,
        "an advertised permanent pair remains a pair with one missing answer"
    );
}
