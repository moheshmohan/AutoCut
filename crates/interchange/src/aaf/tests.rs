//! Structural checks of written AAF files against the required properties and rules of the AAF
//! Object Specification v1.1 and the Edit Protocol, read back through our compound file reader.

use std::collections::{HashMap, HashSet};

use filmcraft_project::{Project, SequenceSettings, TrackKind, TransitionAlign, TransitionId, find_effect};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use super::ids::{self, cls, ddef, def, path, pid};
use super::store::{self, Obj, Value};
use super::*;

fn project() -> (Project, ItemId) {
    let mut p = Project::new("t");
    let info = filmcraft_media::MediaInfo {
        name: "a.mov".into(),
        kind: filmcraft_media::MediaKind::Movie,
        duration: FrameRate::FPS_24.tick_of(2400),
        video: Some(filmcraft_media::VideoStreamInfo {
            width: 1280,
            height: 720,
            frame_rate: FrameRate::FPS_24,
            par: (1, 1),
            codec: String::new(),
            pixel_format: String::new(),
            color: Default::default(),
            has_alpha: false,
            bitrate: None,
            hdr: None,
        }),
        audio_streams: vec![filmcraft_media::AudioStreamInfo { sample_rate: 48_000, channels: 2, codec: String::new(), bits_per_sample: Some(24), name: None }],
        container: String::new(),
        start_timecode: Some(86_400),
        file_size: None,
    };
    let a = p.add_item(
        "a.mov",
        filmcraft_project::Label::Iris,
        filmcraft_project::ItemKind::Media(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::File { path: "/m/a.mov".into() },
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        }),
        None,
    );
    let r = FrameRate::FPS_24;
    let s = p.new_sequence("S", SequenceSettings { frame_rate: r, ..Default::default() }, 1, 1, None);
    let mut ids = Vec::new();
    for (kind, start, dur, src) in
        [(TrackKind::Video, 0, 48, 10), (TrackKind::Video, 48, 48, 200), (TrackKind::Audio, 0, 48, 10), (TrackKind::Audio, 48, 48, 200)]
    {
        let ti = p.make_track_item(a, kind, r.tick_of(start), TimeRange::new(r.tick_of(src), r.tick_of(dur)), r).unwrap();
        ids.push(ti.id);
        let q = p.sequence_mut(s).unwrap();
        q.tracks_mut(kind)[0].items.push(ti);
    }
    for (kind, i, eff) in [(TrackKind::Video, 0, "cross_dissolve"), (TrackKind::Audio, 2, "constant_power")] {
        let id = TransitionId(p.alloc_id());
        let q = p.sequence_mut(s).unwrap();
        q.tracks_mut(kind)[0].transitions.push(filmcraft_project::Transition {
            id,
            effect: find_effect(eff).unwrap().instance(),
            start: r.tick_of(42),
            duration: r.tick_of(12),
            from: Some(ids[i]),
            to: Some(ids[i + 1]),
            align: TransitionAlign::CenterAtCut,
            reverse: false,
            sound: None,
        });
    }
    let q = p.sequence_mut(s).unwrap();
    q.audio_tracks[0].items[1].gain_db = -3.0;
    (p, s)
}

fn walk<'a>(o: &'a Obj, out: &mut Vec<&'a Obj>) {
    out.push(o);
    for (_, v) in &o.props {
        match v {
            Value::Strong(c) => walk(c, out),
            Value::StrongVec(v) | Value::StrongSet(v, _) => v.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
}

fn keys(dict: &Obj, p: u16) -> HashSet<Vec<u8>> {
    dict.objs(p).iter().filter_map(|d| d.data(pid::IDENTIFICATION).map(<[u8]>::to_vec)).collect()
}

fn keys_of(o: &Obj, p: u16, key: u16) -> HashSet<Vec<u8>> {
    o.objs(p).iter().filter_map(|d| d.data(key).map(<[u8]>::to_vec)).collect()
}

/// A written file of `doc`, with 512-byte sectors when `small`.
fn written(doc: &comp::Document, small: bool) -> Vec<u8> {
    let version = if small { filmcraft_cfb::Version::V3 } else { filmcraft_cfb::Version::V4 };
    write::write(doc, version, &mut Report::default()).unwrap()
}

/// [`project`]'s edit as the writer sees it.
fn document() -> comp::Document {
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    read::read(&bytes, &mut Report::default()).unwrap()
}

/// [`document`] with a keyframed gain, a sequence marker, a media marker and a second sound track
/// of embedded audio, so that a file written from it uses every class the writer knows.
fn rich_document() -> comp::Document {
    use crate::comp::{CClip, CItem, CKind, CMarker, CTrack, Gain, Source};
    let rate = FrameRate::FPS_24;
    let mut doc = document();
    let marker = |name: &str| CMarker { start: rate.tick_of(30), duration: rate.tick_of(10), name: name.into(), comment: "colour".into(), color: None };
    doc.sources[0].markers.push(marker("Note"));
    // one second of 48 kHz 16-bit stereo, embedded
    let pcm: Vec<u8> = (0..48_000u32 * 2).flat_map(|i| ((i % 2000) as i16 - 1000).to_le_bytes()).collect();
    doc.sources.push(Source {
        key: "item:2".into(),
        name: "b.wav".into(),
        kind: CKind::Sound,
        path: None,
        channel: None,
        channels: 2,
        file_channels: 2,
        width: 0,
        height: 0,
        frame_rate: rate,
        sample_rate: 48_000,
        bits: 16,
        length: Tick::from_units(48_000, 48_000),
        offset: Tick::ZERO,
        start_tc: None,
        tc_rate: rate,
        embedded: Some(pcm),
        markers: Vec::new(),
        nested: None,
    });
    let embedded = doc.sources.len() - 1;
    let comp = &mut doc.compositions[0];
    comp.markers.push(marker("Fix this"));
    let a1 = comp.tracks.iter_mut().find(|t| t.kind == CKind::Sound).unwrap();
    let Some(CItem::Clip(first)) = a1.items.first_mut() else { panic!("A1 starts with a clip") };
    first.gain = Some(Gain::Varying { linear: true, points: vec![(Tick::ZERO, 0.25), (rate.tick_of(24), 1.0)] });
    let clip = CItem::Clip(CClip { len: rate.tick_of(24), source: embedded, start: Tick::ZERO, gain: None, name: "b".into() });
    comp.tracks.push(CTrack { kind: CKind::Sound, name: "A2".into(), number: 2, channels: 2, items: vec![CItem::Filler(rate.tick_of(12)), clip] });
    doc
}

fn weak_target(v: Option<&Value>, path: [u16; 2]) -> Vec<u8> {
    match v {
        Some(Value::Weak(p, k, key)) if *p == path && *k == pid::META_IDENTIFICATION => key.clone(),
        other => panic!("not a weak reference into {path:04x?}: {other:?}"),
    }
}

/// AAF Object Specification v1.1 §5: "An AAF file shall contain the class model being used by the
/// file in the MetaDictionary object's ClassDefinitions and TypeDefinitions properties." LibAAF
/// refuses a file whose ClassDefinitions set is empty, and the sets were written empty (#323 only
/// made them present). Every property of every object written is defined, with its local tag, on
/// the object's class or an ancestor; every required property defined there is present; and every
/// class, type and reference in that model resolves (craft-libs 0ca01e1f6d, fd23a11d57).
#[test]
fn the_meta_dictionary_holds_the_class_model_of_the_file() {
    for (doc, small, rich) in [(document(), false, false), (rich_document(), false, true), (rich_document(), true, true)] {
        let bytes = written(&doc, small);
        let cf = filmcraft_cfb::CompoundFile::open(&bytes).unwrap();
        assert_eq!(cf.entries[cf.find("MetaDictionary-1").unwrap()].clsid, ids::META_DICTIONARY);
        let root = store::read(&bytes).unwrap();
        let meta = root.strong(pid::ROOT_META_DICTIONARY).unwrap();
        let by_id = |set: u16| -> HashMap<Vec<u8>, &Obj> {
            assert!(matches!(meta.get(set), Some(Value::StrongSet(items, k)) if !items.is_empty() && *k == pid::META_IDENTIFICATION), "{set:#06x}");
            meta.objs(set).iter().map(|o| (o.data(pid::META_IDENTIFICATION).unwrap().to_vec(), o)).collect()
        };
        let (classes, types) = (by_id(pid::META_CLASS_DEFINITIONS), by_id(pid::META_TYPE_DEFINITIONS));
        assert!(classes.values().all(|c| c.class == ids::meta::CLASS_DEFINITION));

        // every class reaches InterchangeObject, or MetaDefinition for the meta-model (each its own
        // parent); every property has a known type
        let interchange_object = ids::class(0x01).to_vec();
        let roots = [interchange_object.clone(), ids::meta_class(0x24).to_vec()];
        // per class: local tag -> required
        let mut defined: HashMap<Vec<u8>, HashMap<u16, bool>> = HashMap::new();
        for (id, c) in &classes {
            let mut at = id.clone();
            for _ in 0..classes.len() {
                at = weak_target(classes[&at].get(pid::CLASS_PARENT), path::META_CLASSES);
                assert!(classes.contains_key(&at), "parent of {id:02x?}");
            }
            assert!(roots.contains(&at), "{id:02x?} reaches {at:02x?}");
            for prop in c.objs(pid::CLASS_PROPERTIES) {
                assert_eq!(prop.class, ids::meta::PROPERTY_DEFINITION);
                assert!(types.contains_key(prop.data(pid::PROPERTY_TYPE).unwrap()), "type of {:?}", prop.string(pid::META_NAME));
                let required = prop.u8(pid::PROPERTY_IS_OPTIONAL) == Some(0);
                assert!(defined.entry(id.clone()).or_default().insert(prop.u16(pid::PROPERTY_LOCAL_ID).unwrap(), required).is_none());
            }
        }
        // every type a type is made of is defined, and every class it refers to
        for t in types.values() {
            for (_, v) in &t.props {
                match v {
                    Value::Weak(p, ..) if *p == path::META_TYPES => assert!(types.contains_key(&weak_target(Some(v), path::META_TYPES))),
                    Value::Weak(..) => assert!(classes.contains_key(&weak_target(Some(v), path::META_CLASSES))),
                    Value::WeakVec(p, _, keys) => assert!(*p == path::META_TYPES.to_vec() && keys.iter().all(|k| types.contains_key(k))),
                    _ => {}
                }
            }
        }

        // every object written uses a defined class and defined properties, and has the required ones
        let header = root.strong(pid::ROOT_HEADER).unwrap();
        let mut all = Vec::new();
        walk(header, &mut all);
        let mut used = HashSet::new();
        for o in all {
            used.insert(o.class);
            let ancestry = |class: &[u8]| {
                let mut at = class.to_vec();
                let mut chain = vec![at.clone()];
                while at != interchange_object {
                    at = weak_target(classes.get(&at).unwrap_or_else(|| panic!("class {at:02x?}")).get(pid::CLASS_PARENT), path::META_CLASSES);
                    chain.push(at.clone());
                }
                chain
            };
            let chain = ancestry(&o.class);
            for (p, _) in &o.props {
                assert!(
                    chain.iter().any(|c| defined.get(c).is_some_and(|d| d.contains_key(p))),
                    "property {p:#06x} of class {:02x?} is not in the meta-dictionary",
                    o.class
                );
            }
            for (p, _) in chain.iter().filter_map(|c| defined.get(c)).flatten().filter(|(_, required)| **required) {
                assert!(o.get(*p).is_some(), "class {:02x?} lacks its required property {p:#06x}", o.class);
            }
        }
        if rich {
            for c in [cls::ESSENCE_DATA, cls::PCM_DESCRIPTOR, cls::COMMENT_MARKER, cls::EVENT_MOB_SLOT, cls::VARYING_VALUE, cls::CONTROL_POINT] {
                assert!(used.contains(&c), "the rich document uses {c:02x?}");
            }
        }
    }
}

/// AAF Object Specification v1.1 §27.19: a weak reference type's TargetSet holds "the AUIDs that
/// specify the properties from the root of the file to the property that has the
/// StrongReferenceSet" of its targets. Walked from the root object through the property
/// definitions in the meta-dictionary, each one reaches a set of objects of the referenced class,
/// by the same local ids that the weak references of that type use in the referenced-properties
/// table, and every written weak reference of that type names an object in that set. Readers that
/// resolve the path (pyaaf2) fail on a step that names no property (craft-libs 0baccd65cd,
/// fd23a11d57).
#[test]
fn every_weak_reference_target_path_resolves_from_the_root() {
    let bytes = written(&rich_document(), false);
    let root = store::read(&bytes).unwrap();
    let meta = root.strong(pid::ROOT_META_DICTIONARY).unwrap();
    let classes: HashMap<Vec<u8>, &Obj> =
        meta.objs(pid::META_CLASS_DEFINITIONS).iter().map(|c| (c.data(pid::META_IDENTIFICATION).unwrap().to_vec(), c)).collect();
    let ancestry = |class: &[u8]| -> Vec<&Obj> {
        let mut at = class.to_vec();
        let mut chain = Vec::new();
        loop {
            let c = classes.get(&at).unwrap_or_else(|| panic!("class {at:02x?}"));
            chain.push(*c);
            let parent = weak_target(c.get(pid::CLASS_PARENT), path::META_CLASSES);
            if parent == at {
                return chain;
            }
            at = parent;
        }
    };
    // the definitions of the properties an object of `class` may have
    let properties = |class: &[u8]| -> Vec<&Obj> { ancestry(class).into_iter().flat_map(|c| c.objs(pid::CLASS_PROPERTIES)).collect() };
    // The meta-dictionary's own properties belong to the meta-model, which the dictionary does not
    // describe: their labels and local ids, from the Elements register.
    let meta_model = [
        (ids::ul([0x06, 0x0E, 0x2B, 0x34, 0x01, 0x01, 0x01, 0x02, 0x06, 0x01, 0x01, 0x07, 0x07, 0x00, 0x00, 0x00]), pid::META_CLASS_DEFINITIONS),
        (ids::ul([0x06, 0x0E, 0x2B, 0x34, 0x01, 0x01, 0x01, 0x02, 0x06, 0x01, 0x01, 0x07, 0x08, 0x00, 0x00, 0x00]), pid::META_TYPE_DEFINITIONS),
    ];
    let header = root.strong(pid::ROOT_HEADER).unwrap();
    let mut all = Vec::new();
    walk(header, &mut all);

    let weak_types: Vec<&Obj> = meta.objs(pid::META_TYPE_DEFINITIONS).iter().filter(|t| t.class == ids::meta::TYPE_WEAK_REFERENCE).collect();
    assert!(!weak_types.is_empty());
    let mut references = 0;
    for t in weak_types {
        let name = t.string(pid::META_NAME).unwrap_or_default();
        let (first, steps) = t.data(pid::WEAK_TARGET_SET).unwrap().as_chunks::<16>().0.split_first().unwrap();
        let in_meta = *first == ids::ROOT_META_DICTIONARY_PROPERTY;
        let (mut object, mut pids) = match *first {
            ids::ROOT_HEADER_PROPERTY => (header, vec![pid::ROOT_HEADER]),
            ids::ROOT_META_DICTIONARY_PROPERTY => (meta, vec![pid::ROOT_META_DICTIONARY]),
            _ => panic!("{name}: the path starts at no property of the root"),
        };
        let mut targets: &[Obj] = &[];
        for (i, label) in steps.iter().enumerate() {
            let p = if in_meta {
                meta_model.iter().find(|(l, _)| l == label).map(|(_, p)| *p)
            } else {
                properties(&object.class).into_iter().find(|d| d.data(pid::META_IDENTIFICATION) == Some(&label[..])).and_then(|d| d.u16(pid::PROPERTY_LOCAL_ID))
            }
            .unwrap_or_else(|| panic!("{name}: step {} is not a property of class {:02x?}", i + 1, object.class));
            pids.push(p);
            if i + 1 < steps.len() {
                object = object.strong(p).unwrap_or_else(|| panic!("{name}: step {} is not a strong reference", i + 1));
            } else {
                assert!(matches!(object.get(p), Some(Value::StrongSet(..))), "{name}: the path ends at a strong reference set");
                targets = object.objs(p);
                let target = weak_target(t.get(pid::WEAK_REFERENCED_TYPE), path::META_CLASSES);
                assert!(classes.contains_key(&target), "{name}: refers to an undefined class");
                // objects of the meta-model's own classes are not described in the dictionary
                for o in targets.iter().filter(|o| !in_meta || classes.contains_key(&o.class[..])) {
                    assert!(ancestry(&o.class).iter().any(|c| c.data(pid::META_IDENTIFICATION) == Some(&target[..])), "{name}: a target of another class");
                }
            }
        }
        let id = t.data(pid::META_IDENTIFICATION).unwrap();
        for o in &all {
            for d in properties(&o.class).into_iter().filter(|d| d.data(pid::PROPERTY_TYPE) == Some(id)) {
                if let Some(Value::Weak(path, key_pid, key)) = o.get(d.u16(pid::PROPERTY_LOCAL_ID).unwrap()) {
                    assert_eq!(path, &pids, "{name}: a weak reference stored with another path");
                    assert!(targets.iter().any(|t| t.data(*key_pid) == Some(&key[..])), "{name}: a weak reference to no object of the set");
                    references += 1;
                }
            }
        }
    }
    assert!(references > 0);
}

/// AAF Object Specification v1.1 §8.5: a ParameterDefinition's Type (required) names the type of
/// the parameter's values. Each one written names the Rational type the values are written with,
/// and that type is in the meta-dictionary (craft-libs fd23a11d57).
#[test]
fn parameter_definitions_name_the_type_of_their_values() {
    let bytes = written(&rich_document(), false);
    let root = store::read(&bytes).unwrap();
    let types = keys_of(root.strong(pid::ROOT_META_DICTIONARY).unwrap(), pid::META_TYPE_DEFINITIONS, pid::META_IDENTIFICATION);
    let dict = root.strong(pid::ROOT_HEADER).unwrap().strong(pid::DICTIONARY).unwrap();
    let definitions = dict.objs(pid::PARAMETER_DEFINITIONS);
    assert!(!definitions.is_empty());
    for d in definitions {
        let ty = weak_target(d.get(pid::PARAMDEF_TYPE), path::META_TYPES);
        assert_eq!(ty, def::TYPE_RATIONAL, "{:?}", d.string(pid::NAME));
        assert!(types.contains(&ty));
    }
    // and the values use that type: an indirect value's type id follows its byte order
    let mut all = Vec::new();
    walk(&root, &mut all);
    let values: Vec<&[u8]> = all.iter().filter_map(|o| o.data(pid::CONSTANT_VALUE).or(o.data(pid::CP_VALUE))).collect();
    assert!(!values.is_empty());
    assert!(values.iter().all(|v| v.get(1..17) == Some(&def::TYPE_RATIONAL[..])));
}

/// A vendor subclass of SourceClip (here two levels deep), defined in the file's meta dictionary,
/// reads as a SourceClip; classes whose chain never reaches a built-in class, even in a loop,
/// change nothing (craft-libs cc3b540e95). Before, such clips were read as gaps.
#[test]
fn extension_classes_read_as_the_built_in_class_they_derive_from() {
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let mut root = store::read(&bytes).unwrap();
    let (vendor, sub, a, b) = ([0xA1; 16], [0xA2; 16], [0xB1; 16], [0xB2; 16]);
    let definition = |id: store::Auid, parent: store::Auid| {
        Obj::new(ids::ul([0x06, 0x0E, 0x2B, 0x34, 0x02, 0x06, 0x01, 0x01, 0x0D, 0x01, 0x01, 0x01, 0x02, 0x01, 0x00, 0x00]))
            .data_prop(pid::META_IDENTIFICATION, id.to_vec())
            .with(pid::CLASS_PARENT, Value::Weak(vec![pid::ROOT_META_DICTIONARY, pid::META_CLASS_DEFINITIONS], pid::META_IDENTIFICATION, parent.to_vec()))
    };
    let meta = strong_mut(&mut root, pid::ROOT_META_DICTIONARY);
    objs_mut(meta, pid::META_CLASS_DEFINITIONS).extend([definition(vendor, cls::SOURCE_CLIP), definition(sub, vendor), definition(a, b), definition(b, a)]);
    let mut renamed = 0;
    for comp in compositions_mut(strong_mut(&mut root, pid::ROOT_HEADER)) {
        for slot in objs_mut(comp, pid::SLOTS) {
            let segment = strong_mut(slot, pid::SEGMENT);
            if segment.class != cls::SEQUENCE {
                continue;
            }
            for c in objs_mut(segment, pid::COMPONENTS).iter_mut().filter(|c| c.class == cls::SOURCE_CLIP) {
                c.class = sub;
                renamed += 1;
            }
        }
    }
    assert!(renamed > 0);
    let extended = store::write(&root, filmcraft_cfb::Version::V4).unwrap();
    let read_clean = |bytes: &[u8]| read::read(bytes, &mut Report::default()).unwrap();
    assert_eq!(read_clean(&extended), read_clean(&bytes));
}

#[test]
fn written_files_have_the_required_structure() {
    let (p, s) = project();
    for small in [false, true] {
        let (bytes, _) = export(&p, s, &AafOptions { small_sectors: small, ..Default::default() }).unwrap();
        // compound file level
        let cf = filmcraft_cfb::CompoundFile::open(&bytes).unwrap();
        assert_eq!(cf.version, if small { 3 } else { 4 });
        assert_eq!(cf.root().clsid, ids::ROOT);
        assert!(cf.read_path("referenced properties").is_ok());
        let h = cf.find("Header-2").unwrap();
        assert_eq!(cf.entries[h].clsid, cls::HEADER);
        assert!(cf.read_path("Header-2/properties").unwrap().starts_with(&[0x4C, 0x20]));

        // object level
        let root = store::read(&bytes).unwrap();
        assert!(root.strong(pid::ROOT_META_DICTIONARY).is_some());
        let header = root.strong(pid::ROOT_HEADER).unwrap();
        for req in [pid::BYTE_ORDER, pid::LAST_MODIFIED, pid::CONTENT, pid::DICTIONARY, pid::VERSION, pid::IDENTIFICATION_LIST, pid::OBJECT_MODEL_VERSION] {
            assert!(header.get(req).is_some(), "Header property {req:#06x}");
        }
        assert_eq!(header.auid(pid::OPERATIONAL_PATTERN), Some(def::OP_EDIT_PROTOCOL));
        let ident = &header.objs(pid::IDENTIFICATION_LIST)[0];
        for req in [pid::COMPANY_NAME, pid::PRODUCT_NAME, pid::PRODUCT_VERSION_STRING, pid::PRODUCT_ID, pid::DATE, pid::GENERATION_AUID] {
            assert!(ident.get(req).is_some(), "Identification property {req:#06x}");
        }
        let dict = header.strong(pid::DICTIONARY).unwrap();
        let ddefs = keys(dict, pid::DATA_DEFINITIONS);
        let opdefs = keys(dict, pid::OPERATION_DEFINITIONS);
        let idefs = keys(dict, pid::INTERPOLATION_DEFINITIONS);
        let cdefs = keys(dict, pid::CONTAINER_DEFINITIONS);
        let pdefs = keys(dict, pid::PARAMETER_DEFINITIONS);
        let content = header.strong(pid::CONTENT).unwrap();
        let mobs = content.objs(pid::MOBS);
        let mob_ids: Vec<[u8; 32]> = mobs.iter().map(|m| m.mob_id(pid::MOB_ID).unwrap()).collect();
        assert_eq!(mob_ids.iter().collect::<HashSet<_>>().len(), mob_ids.len(), "unique mob ids");
        assert!(matches!(content.get(pid::MOBS), Some(Value::StrongSet(_, k)) if *k == pid::MOB_ID));
        let comps: Vec<&Obj> = mobs.iter().filter(|m| m.class == cls::COMPOSITION_MOB).collect();
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].auid(pid::USAGE_CODE), Some(def::USAGE_TOP_LEVEL));
        assert_eq!(mobs.iter().filter(|m| m.class == cls::MASTER_MOB).count(), 1);
        assert_eq!(mobs.iter().filter(|m| m.class == cls::SOURCE_MOB).count(), 3, "picture file, sound file, tape");
        for m in mobs {
            for req in [pid::MOB_ID, pid::MOB_NAME, pid::SLOTS, pid::MOB_LAST_MODIFIED, pid::MOB_CREATION_TIME] {
                assert!(m.get(req).is_some(), "Mob property {req:#06x}");
            }
            if m.class == cls::SOURCE_MOB {
                let d = m.strong(pid::ESSENCE_DESCRIPTION).expect("SourceMob::EssenceDescription");
                if d.class != cls::TAPE_DESCRIPTOR {
                    for req in [pid::SAMPLE_RATE, pid::FILE_LENGTH, pid::CONTAINER_FORMAT] {
                        assert!(d.get(req).is_some(), "FileDescriptor property {req:#06x}");
                    }
                    assert!(cdefs.contains(d.weak_key(pid::CONTAINER_FORMAT).unwrap()));
                    let url = d.objs(pid::LOCATOR)[0].string(pid::URL_STRING).unwrap();
                    assert_eq!(url, "file:///m/a.mov");
                }
                if d.class == cls::PCM_DESCRIPTOR {
                    assert_eq!(d.u32(pid::CHANNELS), Some(2));
                    assert_eq!(d.u32(pid::QUANTIZATION_BITS), Some(24));
                    assert_eq!(d.u16(pid::BLOCK_ALIGN), Some(6));
                }
            }
            for slot in m.objs(pid::SLOTS) {
                assert!(slot.get(pid::SLOT_ID).is_some() && slot.get(pid::SEGMENT).is_some());
                if slot.class == cls::TIMELINE_MOB_SLOT {
                    assert!(slot.rational(pid::EDIT_RATE).is_some_and(|r| r.0 > 0 && r.1 > 0));
                    assert!(slot.get(pid::ORIGIN).is_some());
                }
            }
            let mut all = Vec::new();
            walk(m, &mut all);
            for o in all {
                let is_component = [cls::FILLER, cls::SOURCE_CLIP, cls::SEQUENCE, cls::TRANSITION, cls::OPERATION_GROUP, cls::TIMECODE, cls::COMMENT_MARKER]
                    .contains(&o.class);
                if is_component {
                    let dd = o.weak_key(pid::DATA_DEFINITION).expect("Component::DataDefinition");
                    assert!(ddefs.contains(dd), "data definition in the dictionary");
                    let event_seq = o.class == cls::SEQUENCE && dd == ddef::DESCRIPTIVE_METADATA;
                    assert!(event_seq || o.get(pid::LENGTH).is_some(), "Component::Length");
                }
                if o.class == cls::SOURCE_CLIP {
                    let id = o.mob_id(pid::SOURCE_ID).unwrap();
                    let slot = o.u32(pid::SOURCE_MOB_SLOT_ID).unwrap();
                    assert!(o.get(pid::START_TIME).is_some());
                    if id != [0; 32] {
                        let t = mobs.iter().find(|m| m.mob_id(pid::MOB_ID) == Some(id)).expect("source clip target in the file");
                        assert!(t.objs(pid::SLOTS).iter().any(|s| s.u32(pid::SLOT_ID) == Some(slot)), "target slot exists");
                    }
                }
                if o.class == cls::OPERATION_GROUP {
                    assert!(opdefs.contains(o.weak_key(pid::OPERATION).unwrap()));
                    for prm in o.objs(pid::PARAMETERS) {
                        assert!(pdefs.contains(prm.auid(pid::PARAMETER_DEFINITION).unwrap().as_slice()));
                        if prm.class == cls::VARYING_VALUE {
                            assert!(idefs.contains(prm.weak_key(pid::INTERPOLATION).unwrap()));
                            assert!(!prm.objs(pid::POINT_LIST).is_empty());
                        }
                    }
                }
                if o.class == cls::SEQUENCE && o.get(pid::LENGTH).is_some() {
                    let cs = o.objs(pid::COMPONENTS);
                    let mut sum = 0i64;
                    for (i, c) in cs.iter().enumerate() {
                        let l = c.i64(pid::LENGTH).unwrap();
                        if c.class == cls::TRANSITION {
                            // Edit Protocol: a transition sits between two segments at least as long
                            assert!(i > 0 && i + 1 < cs.len(), "transition at a sequence end");
                            assert!(cs[i - 1].class != cls::TRANSITION && cs[i + 1].class != cls::TRANSITION);
                            assert!(cs[i - 1].i64(pid::LENGTH).unwrap() >= l && cs[i + 1].i64(pid::LENGTH).unwrap() >= l);
                            let cut = c.i64(pid::CUT_POINT).unwrap();
                            assert!((0..=l).contains(&cut));
                            assert!(c.strong(pid::OPERATION_GROUP).is_some());
                            sum -= l;
                        } else {
                            sum += l;
                        }
                    }
                    assert_eq!(sum, o.i64(pid::LENGTH).unwrap(), "sequence length = segments − transitions");
                }
            }
        }
        // the composition: timecode + V1 + A1 slots, the video dissolve and the gain
        let comp = comps[0];
        let slots = comp.objs(pid::SLOTS);
        let tc = slots[0].strong(pid::SEGMENT).unwrap();
        assert_eq!(tc.class, cls::TIMECODE);
        assert_eq!(tc.u16(pid::TC_FPS), Some(24));
        let v1 = slots[1].strong(pid::SEGMENT).unwrap().objs(pid::COMPONENTS);
        assert_eq!(v1.iter().map(|c| c.class).collect::<Vec<_>>(), vec![cls::SOURCE_CLIP, cls::TRANSITION, cls::SOURCE_CLIP]);
        assert_eq!(v1[0].i64(pid::LENGTH), Some(54), "outgoing clip extends to the transition end");
        assert_eq!(v1[2].i64(pid::LENGTH), Some(54), "incoming clip starts at the transition start");
        assert_eq!(v1[2].i64(pid::START_TIME), Some(194));
        assert_eq!(v1[1].i64(pid::CUT_POINT), Some(6));
        assert_eq!(v1[1].strong(pid::OPERATION_GROUP).unwrap().weak_key(pid::OPERATION), Some(&def::VIDEO_DISSOLVE[..]));
        let a1 = slots[2].strong(pid::SEGMENT).unwrap().objs(pid::COMPONENTS);
        assert_eq!(slots[2].rational(pid::EDIT_RATE), Some((48_000, 1)));
        assert_eq!(a1[2].class, cls::OPERATION_GROUP);
        assert_eq!(a1[2].weak_key(pid::OPERATION), Some(&def::MONO_AUDIO_GAIN[..]));
        let amp = a1[2].objs(pid::PARAMETERS)[0].data(pid::CONSTANT_VALUE).unwrap();
        let (n, d) = store::rational_of(&amp[17..]).unwrap();
        assert!((n as f64 / d as f64 - 10f64.powf(-3.0 / 20.0)).abs() < 1e-4);
        assert_eq!(a1[1].strong(pid::OPERATION_GROUP).unwrap().weak_key(pid::OPERATION), Some(&def::MONO_AUDIO_DISSOLVE[..]));
        // weak reference paths are registered
        let rp = cf.read_path("referenced properties").unwrap();
        let pids: Vec<u16> = rp[7..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert!(pids.windows(3).any(|w| w == path::DATA_DEFS));
    }
}

#[test]
fn store_round_trips_every_stored_form() {
    let leaf = |n: u8| Obj::new([n; 16]).data_prop(0x1B01, vec![n; 16]);
    let root = Obj::new(ids::ROOT)
        .data_prop(0x0003, vec![1, 2, 3])
        .with(0x0004, Value::Strong(Box::new(leaf(1).with(0x0005, Value::StrongVec(vec![leaf(2), leaf(3)])))))
        .with(
            0x0002,
            Value::Strong(Box::new(
                Obj::new([9; 16]).with(0x3B04, Value::Strong(Box::new(Obj::new([8; 16]).with(0x2605, Value::StrongSet(vec![leaf(4), leaf(5)], 0x1B01))))),
            )),
        )
        .with(0x0006, Value::Weak(path::DATA_DEFS.to_vec(), 0x1B01, vec![5; 16]))
        .with(0x0007, Value::WeakVec(path::DATA_DEFS.to_vec(), 0x1B01, vec![vec![4; 16], vec![5; 16]]))
        .with(0x0008, Value::Stream((0..10_000u32).map(|i| i as u8).collect()));
    for v in [filmcraft_cfb::Version::V3, filmcraft_cfb::Version::V4] {
        let bytes = store::write(&root, v).unwrap();
        assert_eq!(store::read(&bytes).unwrap(), root);
    }
    // a data value longer than a property can hold is an error, not a panic
    assert!(store::write(&Obj::new(ids::ROOT).data_prop(1, vec![0; 70_000]), filmcraft_cfb::Version::V4).is_err());
}

/// The property `p` of `o` as a list of objects, to change.
fn objs_mut(o: &mut Obj, p: u16) -> &mut Vec<Obj> {
    match o.props.iter_mut().find(|(k, _)| *k == p).map(|(_, v)| v) {
        Some(Value::StrongVec(v)) | Some(Value::StrongSet(v, _)) => v,
        _ => panic!("no object list {p:#06x}"),
    }
}

fn strong_mut(o: &mut Obj, p: u16) -> &mut Obj {
    match o.props.iter_mut().find(|(k, _)| *k == p).map(|(_, v)| v) {
        Some(Value::Strong(v)) => v,
        _ => panic!("no object {p:#06x}"),
    }
}

fn is_picture(o: &Obj) -> bool {
    o.weak_key(pid::DATA_DEFINITION) == Some(&ddef::PICTURE[..])
}

/// How Premiere Pro 26.5.2 lays a sequence with a nested sequence out in AAF (seen in a file it
/// exported): every composition is tagged top-level, the nested one too; all video tracks of a
/// composition are in ONE slot, a nested scope with a segment per track, lowest first; a clip of
/// the nested sequence is a source clip that points at its composition. Our own file is rewritten
/// into that layout and must read back as the same edit.
#[test]
fn premiere_style_layers_and_nested_compositions_are_read() {
    let (mut p, inner) = project();
    let r = FrameRate::FPS_24;
    let outer = p.new_sequence("Outer", SequenceSettings { frame_rate: r, ..Default::default() }, 3, 1, None);
    let media = p.sequence(inner).unwrap().video_tracks[0].items[0].item;
    for (kind, track, item, start, dur, src) in [
        (TrackKind::Video, 0, media, 0, 30, 5),
        (TrackKind::Video, 1, inner, 10, 40, 12),
        (TrackKind::Audio, 0, inner, 10, 40, 12),
        (TrackKind::Video, 2, media, 60, 20, 100),
    ] {
        let ti = p.make_track_item(item, kind, r.tick_of(start), TimeRange::new(r.tick_of(src), r.tick_of(dur)), r).unwrap();
        p.sequence_mut(outer).unwrap().tracks_mut(kind)[track].items.push(ti);
    }
    let (ours, report) = export(&p, outer, &AafOptions::default()).unwrap();
    assert!(!report.has_warnings(), "{report}");

    let mut root = store::read(&ours).unwrap();
    let content = strong_mut(strong_mut(&mut root, pid::ROOT_HEADER), pid::CONTENT);
    let mut compositions = 0;
    for mob in objs_mut(content, pid::MOBS).iter_mut().filter(|m| m.class == cls::COMPOSITION_MOB) {
        compositions += 1;
        mob.set(pid::USAGE_CODE, Value::Data(def::USAGE_TOP_LEVEL.to_vec()));
        let slots = objs_mut(mob, pid::SLOTS);
        let picture: Vec<usize> = slots.iter().enumerate().filter(|(_, s)| s.strong(pid::SEGMENT).is_some_and(is_picture)).map(|(i, _)| i).collect();
        let layers: Vec<Obj> = picture.iter().map(|&i| slots[i].strong(pid::SEGMENT).unwrap().clone()).collect();
        let length = layers.iter().filter_map(|l| l.i64(pid::LENGTH)).max().unwrap_or(0);
        let scope = Obj::new(cls::NESTED_SCOPE)
            .with(pid::DATA_DEFINITION, Value::Weak(path::DATA_DEFS.to_vec(), pid::IDENTIFICATION, ddef::PICTURE.to_vec()))
            .data_prop(pid::LENGTH, length.to_le_bytes().to_vec())
            .with(pid::NESTED_SLOTS, Value::StrongVec(layers));
        // the first video slot keeps its id (clips of the nested sequence point at it) and holds
        // every layer; the other video slots go
        slots[picture[0]].set(pid::SEGMENT, Value::Strong(Box::new(scope)));
        for &i in picture[1..].iter().rev() {
            slots.remove(i);
        }
    }
    assert_eq!(compositions, 2);
    let theirs = store::write(&root, filmcraft_cfb::Version::V4).unwrap();
    assert_ne!(theirs, ours);

    let opts = ImportOptions::default();
    let (want, _, _) = import(&ours, &opts).unwrap();
    let (got, _, report) = import(&theirs, &opts).unwrap();
    assert!(!report.has_warnings(), "{report}");
    // one edit; the nested composition is a sequence it uses, not a second edit
    assert_eq!(got.sequences.len(), 1);
    let shape =
        |imp: &Imported| {
            let mut out = Vec::new();
            for item in imp.project.items.values() {
                let Some(q) = imp.project.sequence(item.id) else { continue };
                for (kind, tracks) in [("V", &q.video_tracks), ("A", &q.audio_tracks)] {
                    for (n, t) in tracks.iter().enumerate() {
                        for c in &t.items {
                            let source = imp.project.item(c.item).map(|i| i.name.clone()).unwrap_or_default();
                            out.push((item.name.clone(), format!("{kind}{}", n + 1), source, c.start, c.duration, c.source_in, c.link.is_some()));
                        }
                        out.extend(t.transitions.iter().map(|x| {
                            (item.name.clone(), format!("{kind}{} transition", n + 1), x.effect.effect.clone(), x.start, x.duration, Tick::ZERO, false)
                        }));
                    }
                }
            }
            out.sort();
            out
        };
    assert_eq!(shape(&got), shape(&want));
    // and that edit is the one that was exported: three video tracks, the nest on the second
    let q = got.project.sequence(got.sequences[0]).unwrap();
    assert_eq!(q.video_tracks.iter().map(|t| t.items.len()).collect::<Vec<_>>(), [1, 1, 1]);
    let nest = &q.video_tracks[1].items[0];
    assert_eq!(got.project.item(nest.item).unwrap().name, "S");
    assert_eq!((nest.start, nest.duration, nest.source_in), (r.tick_of(10), r.tick_of(40), r.tick_of(12)));
    assert_eq!(nest.link, q.audio_tracks[0].items[0].link);
    assert!(nest.link.is_some());
}

#[test]
fn audio_tracks_keep_their_names() {
    // A track named as a role (what a sound editor's DAW should show), whole and broken out.
    let (mut p, s) = project();
    p.sequence_mut(s).unwrap().audio_tracks[0].name = "Dialogue.Dialogue-1".into();
    let names = |p: &Project, opts: &AafOptions| {
        let (bytes, _) = export(p, s, opts).unwrap();
        let (imported, _, _) = import(&bytes, &ImportOptions::default()).unwrap();
        let seq = imported.project.sequence(imported.sequences[0]).unwrap();
        seq.audio_tracks.iter().map(|t| t.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(names(&p, &AafOptions::default()), ["Dialogue.Dialogue-1"]);
    let mut broken = AafOptions::default();
    broken.media.breakout_to_mono = true;
    assert_eq!(names(&p, &broken), ["Dialogue.Dialogue-1 L", "Dialogue.Dialogue-1 R"]);
    // No name: written numbered (`A1`), as before, and read back with the reader's own name.
    p.sequence_mut(s).unwrap().audio_tracks[0].name.clear();
    assert_eq!(names(&p, &AafOptions::default()), ["Audio 1"], "the reader's own name");
    // Names that start with a character of more than one byte come back as they are.
    for name in ["é", "音声", "🎤 Dialogue", "Ä1"] {
        p.sequence_mut(s).unwrap().audio_tracks[0].name = name.into();
        assert_eq!(names(&p, &AafOptions::default()), [name]);
    }
}

/// A 24 fps, 48 kHz sequence with one picture and one sound clip of `path`, a file whose picture
/// runs at `video` and whose sound at `sample_rate`: each clip 2 s long from 1 s into the file.
fn mixed_rate_project(path: &str, video: FrameRate, sample_rate: u32) -> (Project, ItemId) {
    let mut p = Project::new("t");
    let info = filmcraft_media::MediaInfo {
        name: "a.mov".into(),
        kind: filmcraft_media::MediaKind::Movie,
        duration: Tick::from_units(100, 1),
        video: Some(filmcraft_media::VideoStreamInfo {
            width: 1280,
            height: 720,
            frame_rate: video,
            par: (1, 1),
            codec: String::new(),
            pixel_format: String::new(),
            color: Default::default(),
            has_alpha: false,
            bitrate: None,
            hdr: None,
        }),
        audio_streams: vec![filmcraft_media::AudioStreamInfo { sample_rate, channels: 2, codec: String::new(), bits_per_sample: Some(24), name: None }],
        container: String::new(),
        start_timecode: None,
        file_size: None,
    };
    let a = p.add_item(
        "a.mov",
        filmcraft_project::Label::Iris,
        filmcraft_project::ItemKind::Media(filmcraft_project::MediaClip {
            media: filmcraft_project::MediaRef::File { path: path.into() },
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            identity: None,
        }),
        None,
    );
    let r = FrameRate::FPS_24;
    let s = p.new_sequence("S", SequenceSettings { frame_rate: r, sample_rate: 48_000, ..Default::default() }, 1, 1, None);
    for kind in [TrackKind::Video, TrackKind::Audio] {
        let ti = p.make_track_item(a, kind, Tick::ZERO, TimeRange::new(Tick::from_units(1, 1), Tick::from_units(2, 1)), r).unwrap();
        p.sequence_mut(s).unwrap().tracks_mut(kind)[0].items.push(ti);
    }
    (p, s)
}

/// Every source clip below `o`.
fn clips_mut<'a>(o: &'a mut Obj, out: &mut Vec<&'a mut Obj>) {
    if o.class == cls::SOURCE_CLIP {
        out.push(o);
        return;
    }
    for (_, v) in &mut o.props {
        match v {
            Value::Strong(c) => clips_mut(c, out),
            Value::StrongVec(v) | Value::StrongSet(v, _) => v.iter_mut().for_each(|c| clips_mut(c, out)),
            _ => {}
        }
    }
}

/// Rewrite an exported file: `f` gets its header object.
fn rewritten(bytes: &[u8], f: impl FnOnce(&mut Obj)) -> Vec<u8> {
    let mut root = store::read(bytes).unwrap();
    f(strong_mut(&mut root, pid::ROOT_HEADER));
    store::write(&root, filmcraft_cfb::Version::V4).unwrap()
}

/// The composition mobs of a header.
fn compositions_mut(header: &mut Obj) -> Vec<&mut Obj> {
    objs_mut(strong_mut(header, pid::CONTENT), pid::MOBS).iter_mut().filter(|m| m.class == cls::COMPOSITION_MOB).collect()
}

/// What the file says about who wrote it: another application's product id.
fn as_if_written_elsewhere(header: &mut Obj) {
    for ident in objs_mut(header, pid::IDENTIFICATION_LIST) {
        ident.set(pid::PRODUCT_ID, Value::Data([7; 16].to_vec()));
    }
}

/// A FilmCraft file from before AV83: no start-rate tag on its compositions.
fn without_start_rate_tag(header: &mut Obj) {
    for c in compositions_mut(header) {
        objs_mut(c, pid::MOB_USER_COMMENTS).retain(|t| t.string(pid::TAG_NAME).as_deref() != Some(ids::SOURCE_START_TAG));
    }
}

/// Source in of the first clip on V1 and A1 of the first imported sequence.
fn source_ins(bytes: &[u8]) -> ([Tick; 2], Report) {
    let (imported, _, report) = import(bytes, &ImportOptions::default()).unwrap();
    let q = imported.project.sequence(imported.sequences[0]).unwrap();
    ([q.video_tracks[0].items[0].source_in, q.audio_tracks[0].items[0].source_in], report)
}

/// A source clip's StartTime counts edit units of the slot it refers to (the master clip's, at
/// the file's own rate), not of the composition slot that holds it (craft-libs 3728fd1ffb). A
/// 25 fps, 44.1 kHz file in a 24 fps, 48 kHz sequence, used from 1 s in: 25 frames and 44,100
/// samples on disk. FilmCraft wrote 24 and 48,000, which other applications read as 0.96 s and
/// 1.088 s, and read such files from other applications wrong the same way.
#[test]
fn source_clip_starts_count_the_referenced_slots_edit_units() {
    let (p, s) = mixed_rate_project("/m/a.mov", FrameRate::FPS_25, 44_100);
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let mut root = store::read(&bytes).unwrap();
    let content = strong_mut(strong_mut(&mut root, pid::ROOT_HEADER), pid::CONTENT);
    let comp = objs_mut(content, pid::MOBS).iter_mut().find(|m| m.class == cls::COMPOSITION_MOB).unwrap();
    let mut clips = Vec::new();
    clips_mut(comp, &mut clips);
    let mut starts: Vec<i64> = clips.iter().filter_map(|c| c.i64(pid::START_TIME)).collect();
    starts.sort();
    assert_eq!(starts, [25, 44_100], "1 s at 25 fps and at 44.1 kHz");

    let one = Tick::from_units(1, 1);
    // the round trip
    let (ins, report) = source_ins(&bytes);
    assert_eq!(ins, [one, one]);
    assert!(!report.mentions("earlier FilmCraft"), "{report}");
    // another application's file says the same: read the same
    let foreign = rewritten(&bytes, |h| {
        as_if_written_elsewhere(h);
        without_start_rate_tag(h);
    });
    assert_eq!(source_ins(&foreign).0, [one, one]);
}

/// AAFs FilmCraft wrote before AV83 (and upstream FilmCraft's) count clip starts in the
/// composition slot's edit units. They have FilmCraft's product id and no start-rate tag, and
/// still read as they were written; another application's file with the same numbers is read
/// by the specification.
#[test]
fn earlier_filmcraft_files_keep_their_clip_starts() {
    let (p, s) = mixed_rate_project("/m/a.mov", FrameRate::FPS_25, 44_100);
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let legacy_starts = |h: &mut Obj| {
        for c in compositions_mut(h) {
            let mut clips = Vec::new();
            clips_mut(c, &mut clips);
            for clip in clips {
                let old = match clip.i64(pid::START_TIME) {
                    Some(25) => 24i64,
                    Some(44_100) => 48_000,
                    other => panic!("unexpected start {other:?}"),
                };
                clip.set(pid::START_TIME, Value::Data(old.to_le_bytes().to_vec()));
            }
        }
    };
    let old = rewritten(&bytes, |h| {
        without_start_rate_tag(h);
        legacy_starts(h);
    });
    let one = Tick::from_units(1, 1);
    let (ins, report) = source_ins(&old);
    assert_eq!(ins, [one, one], "read as FilmCraft wrote it");
    assert!(report.mentions("earlier FilmCraft"), "{report}");
    // the same numbers from another application count the referenced slots' units
    let theirs = rewritten(&old, as_if_written_elsewhere);
    assert_eq!(source_ins(&theirs).0, [Tick::from_units(24, 25), Tick::from_units(48_000, 44_100)]);
}

/// A clip without a "Clip Name" tag is named after the master clip it refers to, not left
/// unnamed (craft-libs 70fabd64dc): the import used to name it after the file mob.
#[test]
fn an_unnamed_clip_takes_its_master_clips_name() {
    let (p, s) = mixed_rate_project("/m/a.mov", FrameRate::FPS_24, 48_000);
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let renamed = rewritten(&bytes, |h| {
        let content = strong_mut(h, pid::CONTENT);
        let master = objs_mut(content, pid::MOBS).iter_mut().find(|m| m.class == cls::MASTER_MOB).unwrap();
        master.set(pid::MOB_NAME, Value::Data(store::utf16z("Master edit")));
    });
    let (imported, _, _) = import(&renamed, &ImportOptions::default()).unwrap();
    let q = imported.project.sequence(imported.sequences[0]).unwrap();
    assert_eq!(q.video_tracks[0].items[0].name, "Master edit");
    assert_eq!(q.audio_tracks[0].items[0].name, "Master edit");
}

/// The URL in a relative locator is percent-encoded on export and decoded on import (craft-libs
/// d6134e51cb); FilmCraft's earlier files wrote the path raw and still read as written.
#[test]
fn relative_media_locators_are_urls() {
    let path = "Audio Files/100%20 #1.wav";
    let (p, s) = mixed_rate_project(path, FrameRate::FPS_24, 48_000);
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let root = store::read(&bytes).unwrap();
    let mut all = Vec::new();
    walk(&root, &mut all);
    let urls: Vec<String> = all.iter().filter(|o| o.class == cls::NETWORK_LOCATOR).filter_map(|o| o.string(pid::URL_STRING)).collect();
    assert!(!urls.is_empty() && urls.iter().all(|u| u == "Audio%20Files/100%2520%20%231.wav"), "{urls:?}");
    let media_path = |bytes: &[u8]| {
        let (imported, _, _) = import(bytes, &ImportOptions::default()).unwrap();
        let q = imported.project.sequence(imported.sequences[0]).unwrap();
        let item = q.video_tracks[0].items[0].item;
        match &imported.project.item(item).unwrap().as_media().unwrap().media {
            filmcraft_project::MediaRef::File { path } => path.clone(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(media_path(&bytes), path);
    let set_url = |h: &mut Obj, url: &str| {
        let mut all = Vec::new();
        locators_mut(h, &mut all);
        for l in all {
            l.set(pid::URL_STRING, Value::Data(store::utf16z(url)));
        }
    };
    // another application's relative URL
    let theirs = rewritten(&bytes, |h| {
        as_if_written_elsewhere(h);
        set_url(h, "Audio%20Files/Di%C3%A1logo%20%231.wav");
    });
    assert_eq!(media_path(&theirs), "Audio Files/Diálogo #1.wav");
    // FilmCraft's earlier files: the raw path
    let old = rewritten(&bytes, |h| {
        without_start_rate_tag(h);
        set_url(h, path);
    });
    assert_eq!(media_path(&old), path);
}

fn locators_mut<'a>(o: &'a mut Obj, out: &mut Vec<&'a mut Obj>) {
    if o.class == cls::NETWORK_LOCATOR {
        out.push(o);
        return;
    }
    for (_, v) in &mut o.props {
        match v {
            Value::Strong(c) => locators_mut(c, out),
            Value::StrongVec(v) | Value::StrongSet(v, _) => v.iter_mut().for_each(|c| locators_mut(c, out)),
            _ => {}
        }
    }
}

/// A selector or nested scope is read as one of its inputs, and the report says so (craft-libs
/// 584d87f9e1).
#[test]
fn flattened_selectors_and_nested_scopes_are_reported() {
    let (p, s) = mixed_rate_project("/m/a.mov", FrameRate::FPS_24, 48_000);
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    for (class, property, message) in
        [(cls::SELECTOR, pid::SELECTED, "selector was flattened"), (cls::NESTED_SCOPE, pid::NESTED_SLOTS, "nested scope was flattened")]
    {
        let wrapped = rewritten(&bytes, |h| {
            let comp = compositions_mut(h).into_iter().next().unwrap();
            let slot = objs_mut(comp, pid::SLOTS)
                .iter_mut()
                .find(|slot| slot.strong(pid::SEGMENT).is_some_and(|g| g.class == cls::SEQUENCE && g.weak_key(pid::DATA_DEFINITION) == Some(&ddef::SOUND[..])))
                .unwrap();
            let segment = strong_mut(slot, pid::SEGMENT);
            let child = segment.clone();
            let mut wrapper = Obj::new(class)
                .with(pid::DATA_DEFINITION, child.get(pid::DATA_DEFINITION).unwrap().clone())
                .with(pid::LENGTH, child.get(pid::LENGTH).unwrap().clone());
            wrapper.set(property, if class == cls::SELECTOR { Value::Strong(Box::new(child)) } else { Value::StrongVec(vec![child]) });
            *segment = wrapper;
        });
        let (imported, _, report) = import(&wrapped, &ImportOptions::default()).unwrap();
        assert!(report.mentions(message), "{report}");
        let q = imported.project.sequence(imported.sequences[0]).unwrap();
        assert_eq!(q.audio_tracks[0].items.len(), 1, "the input is still read");
    }
}

/// The sound slot (A1) of the first composition below a file's root.
fn a1_components(root: &mut Obj) -> &mut Vec<Obj> {
    let comp = compositions_mut(strong_mut(root, pid::ROOT_HEADER)).into_iter().next().unwrap();
    let slot = objs_mut(comp, pid::SLOTS)
        .iter_mut()
        .find(|slot| slot.strong(pid::SEGMENT).is_some_and(|g| g.class == cls::SEQUENCE && g.weak_key(pid::DATA_DEFINITION) == Some(&ddef::SOUND[..])))
        .unwrap();
    objs_mut(strong_mut(slot, pid::SEGMENT), pid::COMPONENTS)
}

/// `0x9D2EA893…` is MonoAudioPan and `0x9D2EA894…` MonoAudioGain (craft-libs f2c6c09fcb). The ids
/// are spelled out here, apart from the writer's. The writer emits MonoAudioGain; the reader takes
/// MonoAudioPan with a single Amplitude parameter (how FilmCraft and AutoCut wrote gain before
/// AV183) as gain, and bypasses a real pan around it with a warning instead of reading its
/// balance as the clip's gain.
#[test]
fn mono_gain_and_pan_preserve_the_underlying_edit() {
    let tail = [0x8a, 0x38, 0x00, 0x50, 0x04, 0x0e, 0xf7, 0xd2];
    let gain_id = ids::guid(0x9d2ea894, 0x0968, 0x11d3, tail);
    let pan_id = ids::guid(0x9d2ea893, 0x0968, 0x11d3, tail);
    let pan_parameter = ids::guid(0xe4962322, 0x2267, 0x11d3, [0x8a, 0x4c, 0, 0x50, 4, 0x0e, 0xf7, 0xd2]);
    let op = |id: store::Auid| Value::Weak(path::OPERATION_DEFS.to_vec(), pid::IDENTIFICATION, id.to_vec());
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let expected = read::read(&bytes, &mut Report::default()).unwrap();
    let gains: Vec<_> = expected.compositions[0]
        .tracks
        .iter()
        .flat_map(|t| &t.items)
        .filter_map(|i| if let comp::CItem::Clip(c) = i { c.gain.clone() } else { None })
        .collect();
    assert_eq!(gains.len(), 1, "the -3 dB clip");
    for inner_id in [gain_id, pan_id] {
        let mut root = store::read(&bytes).unwrap();
        let components = a1_components(&mut root);
        let inner = components.iter_mut().find(|c| c.class == cls::OPERATION_GROUP).unwrap();
        assert_eq!(inner.weak_key(pid::OPERATION), Some(gain_id.as_slice()), "the writer emits MonoAudioGain");
        inner.set(pid::OPERATION, op(inner_id));
        let mut pan = inner.clone();
        pan.set(pid::OPERATION, op(pan_id));
        let balance = &mut objs_mut(&mut pan, pid::PARAMETERS)[0];
        balance.set(pid::PARAMETER_DEFINITION, Value::Data(pan_parameter.to_vec()));
        balance.set(pid::CONSTANT_VALUE, Value::Data(write::indirect(def::TYPE_RATIONAL, &store::rational(0, 1))));
        pan.set(pid::INPUT_SEGMENTS, Value::StrongVec(vec![inner.clone()]));
        *inner = pan;
        let mut report = Report::default();
        let got = read::read(&store::write(&root, filmcraft_cfb::Version::V4).unwrap(), &mut report).unwrap();
        assert_eq!(got.compositions, expected.compositions);
        assert_eq!(got.sources, expected.sources);
        assert!(report.mentions("other than audio gain"), "pan is bypassed and must be reported: {report}");
    }
}

/// An outer gain group combines with the clip's own gain instead of replacing it (craft-libs
/// bd23083f16): two writer-made gain groups nested around the first A1 clip, the inner one under
/// the id FilmCraft used before AV183. Both groups have the same length.
#[test]
fn nested_mono_gain_preserves_the_inner_edit() {
    use crate::comp::{CItem, Gain};
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let base = read::read(&bytes, &mut Report::default()).unwrap();
    let track = base.compositions[0].tracks.iter().position(|t| t.kind == comp::CKind::Sound).unwrap();
    let [CItem::Clip(first), _, CItem::Clip(last)] = base.compositions[0].tracks[track].items.as_slice() else { panic!("expected two clips") };
    assert_eq!(first.len, last.len, "both groups have the same length");
    let len = first.len;
    let ramp = |end| Gain::Varying { linear: true, points: vec![(Tick::ZERO, 0.0), (len, end)] };
    for (inner, outer, expected, warn) in [
        (Gain::Constant(0.5), Gain::Constant(0.25), Gain::Constant(0.125), false),
        (ramp(1.0), Gain::Constant(0.5), ramp(0.5), false),
        (Gain::Constant(0.5), ramp(1.0), ramp(0.5), false),
        (ramp(1.0), ramp(0.5), ramp(1.0), true),
    ] {
        let mut doc = base.clone();
        let [CItem::Clip(first), _, CItem::Clip(last)] = doc.compositions[0].tracks[track].items.as_mut_slice() else { panic!("expected two clips") };
        first.gain = Some(inner);
        last.gain = Some(outer);
        let mut root = store::read(&write::write(&doc, filmcraft_cfb::Version::V4, &mut Report::default()).unwrap()).unwrap();
        let components = a1_components(&mut root);
        let mut wrapper = components[2].clone();
        assert_eq!(wrapper.class, cls::OPERATION_GROUP);
        components[0].set(pid::OPERATION, Value::Weak(path::OPERATION_DEFS.to_vec(), pid::IDENTIFICATION, def::MONO_AUDIO_PAN.to_vec()));
        wrapper.set(pid::INPUT_SEGMENTS, Value::StrongVec(vec![components[0].clone()]));
        components[0] = wrapper;

        let mut report = Report::default();
        let got = read::read(&store::write(&root, filmcraft_cfb::Version::V4).unwrap(), &mut report).unwrap();
        let CItem::Clip(first) = &got.compositions[0].tracks[track].items[0] else { panic!("expected the nested clip") };
        assert_eq!(first.gain.as_ref(), Some(&expected));
        assert_eq!(report.mentions("nested audio gains could not be combined"), warn, "{report}");
    }
}

fn timecodes_mut<'a>(o: &'a mut Obj, out: &mut Vec<&'a mut Obj>) {
    if o.class == cls::TIMECODE {
        out.push(o);
        return;
    }
    for (_, v) in &mut o.props {
        match v {
            Value::Strong(c) => timecodes_mut(c, out),
            Value::StrongVec(v) | Value::StrongSet(v, _) => v.iter_mut().for_each(|c| timecodes_mut(c, out)),
            _ => {}
        }
    }
}

/// AAF imports end with the same bounding pass as the text formats (upstream #2786): a
/// composition whose timecode starts at `i64::MAX` frames was imported as is, and every export of
/// the sequence then overflowed adding frame numbers to it. It starts at 0, with a warning.
#[test]
fn an_absurd_composition_start_timecode_is_reset() {
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let mut rewrote = 0;
    let absurd = rewritten(&bytes, |h| {
        for c in compositions_mut(h) {
            let mut tcs = Vec::new();
            timecodes_mut(c, &mut tcs);
            for tc in tcs {
                tc.set(pid::TC_START, Value::Data(i64::MAX.to_le_bytes().to_vec()));
                rewrote += 1;
            }
        }
    });
    assert!(rewrote > 0, "the composition has a timecode");
    let (imported, _, report) = import(&absurd, &ImportOptions::default()).unwrap();
    let q = imported.project.sequence(imported.sequences[0]).unwrap();
    assert_eq!(q.start_timecode, 0);
    assert!(report.mentions("out-of-range start timecode"), "{report}");
    assert_eq!(q.check_bounds(), Ok(()));
    // the sequence exports again
    export(&imported.project, imported.sequences[0], &AafOptions::default()).unwrap();
}

// ---- audio sample rates (craft-libs afb02f5693, 267600721c, 34b973c9ff, e3d4067b83, 897e28f6ca,
// bd521f51c1)

/// [`project`]'s edit with its sound media at `media_rate` and its sound slots clocked at 25 fps,
/// with no sample-rate tag, as an editor other than FilmCraft writes it.
fn picture_clocked_sound(media_rate: u32) -> Obj {
    let (p, s) = project();
    let (bytes, _) = export(&p, s, &AafOptions::default()).unwrap();
    let mut doc = read::read(&bytes, &mut Report::default()).unwrap();
    for source in doc.sources.iter_mut().filter(|s| s.kind == comp::CKind::Sound) {
        source.sample_rate = media_rate;
    }
    doc.compositions[0].sample_rate = 25;
    let mut root = store::read(&write::write(&doc, filmcraft_cfb::Version::V4, &mut Report::default()).unwrap()).unwrap();
    let header = strong_mut(&mut root, pid::ROOT_HEADER);
    as_if_written_elsewhere(header);
    for c in compositions_mut(header) {
        c.props.retain(|(p, _)| *p != pid::MOB_USER_COMMENTS);
    }
    root
}

/// The descriptor of the sound file mob below `root`.
fn sound_descriptor(root: &mut Obj) -> &mut Obj {
    let content = strong_mut(strong_mut(root, pid::ROOT_HEADER), pid::CONTENT);
    let file = objs_mut(content, pid::MOBS).iter_mut().find(|m| m.strong(pid::ESSENCE_DESCRIPTION).is_some_and(|d| d.class == cls::PCM_DESCRIPTOR)).unwrap();
    strong_mut(file, pid::ESSENCE_DESCRIPTION)
}

/// Make the sound descriptor a WAVE descriptor: no AudioSamplingRate, a picture-rate SampleRate,
/// and `summary` as the media file's header.
fn as_wave_descriptor(d: &mut Obj, summary: Vec<u8>) {
    d.class = cls::WAVE_DESCRIPTOR;
    d.props.retain(|(p, _)| ![pid::AUDIO_SAMPLING_RATE, pid::CHANNELS, pid::QUANTIZATION_BITS, pid::BLOCK_ALIGN, pid::AVERAGE_BPS, pid::LOCKED].contains(p));
    d.set(pid::SAMPLE_RATE, Value::Data(store::rational(25, 1)));
    d.set(pid::FILE_LENGTH, Value::Data(2500i64.to_le_bytes().to_vec()));
    d.set(pid::WAVE_SUMMARY, Value::Data(summary));
}

fn read_with_report(root: &Obj) -> (comp::Document, Report) {
    let mut report = Report::default();
    let doc = read::read(&store::write(root, filmcraft_cfb::Version::V4).unwrap(), &mut report).unwrap();
    (doc, report)
}

fn sound_rate(doc: &comp::Document) -> u32 {
    doc.sources.iter().find(|s| s.kind == comp::CKind::Sound).unwrap().sample_rate
}

/// Sound slots clocked at the picture rate with no sample-rate tag were read at 48 kHz whatever
/// the media: the edit now takes the rate most of its sound clips' media play at.
#[test]
fn sound_slots_at_the_picture_rate_take_the_sample_rate_of_their_media() {
    let (doc, report) = read_with_report(&picture_clocked_sound(44_100));
    assert!(!report.mentions("48 kHz assumed"), "{report}");
    assert_eq!(doc.compositions[0].sample_rate, 44_100);
}

/// A WAVE descriptor has no AudioSamplingRate: its summary, the media file's own header, says the
/// rate, even when its SampleRate is the picture rate; also when the summary ends after its format
/// chunk, and in an RF64 or BW64 container.
#[test]
fn a_wave_summary_gives_the_media_sample_rate() {
    let whole = crate::wav::wav_header(0, 2, 96_000, 24);
    let data = whole.windows(4).position(|w| w == b"data").unwrap();
    let mut rf64 = whole.clone();
    rf64[..4].copy_from_slice(b"RF64");
    let mut bw64 = whole.clone();
    bw64[..4].copy_from_slice(b"BW64");
    for (what, summary) in [("RIFF", whole.clone()), ("no data chunk", whole[..data].to_vec()), ("RF64", rf64), ("BW64", bw64)] {
        let mut root = picture_clocked_sound(44_100);
        as_wave_descriptor(sound_descriptor(&mut root), summary);
        let (doc, report) = read_with_report(&root);
        assert!(!report.mentions("48 kHz assumed"), "{what}: {report}");
        assert_eq!(sound_rate(&doc), 96_000, "{what}");
        assert_eq!(doc.compositions[0].sample_rate, 96_000, "{what}");
    }
}

/// An AIFC descriptor's summary gives the rate from its COMM chunk's extended float.
#[test]
fn an_aifc_summary_gives_the_media_sample_rate() {
    let mut root = picture_clocked_sound(44_100);
    let d = sound_descriptor(&mut root);
    as_wave_descriptor(d, Vec::new());
    d.class = cls::AIFC_DESCRIPTOR;
    d.props.retain(|(p, _)| *p != pid::WAVE_SUMMARY);
    d.set(pid::AIFC_SUMMARY, Value::Data(crate::wav::aiff_header(0, 2, 88_200, 16)));
    let (doc, _) = read_with_report(&root);
    assert_eq!(sound_rate(&doc), 88_200);
    assert_eq!(doc.compositions[0].sample_rate, 88_200);
}

/// A SampleRate at a picture rate such as 30000/1001 is not taken for the media's sample rate
/// (it read as 30000 Hz and could become the edit's rate); with nothing else to go by the edit is
/// read at 48 kHz, and the report says it was assumed.
#[test]
fn a_picture_rate_sample_rate_is_not_an_audio_rate() {
    let mut root = picture_clocked_sound(44_100);
    let d = sound_descriptor(&mut root);
    d.props.retain(|(p, _)| *p != pid::AUDIO_SAMPLING_RATE);
    d.set(pid::SAMPLE_RATE, Value::Data(store::rational(30_000, 1001)));
    let (doc, report) = read_with_report(&root);
    assert_eq!(doc.compositions[0].sample_rate, 48_000);
    assert!(report.mentions("48 kHz assumed"), "{report}");
    // with no rate anywhere, the same
    let (doc, report) = read_with_report(&picture_clocked_sound(25));
    assert_eq!(doc.compositions[0].sample_rate, 48_000);
    assert!(report.mentions("48 kHz assumed"), "{report}");
}

/// A whole rate stored unreduced, such as 88200/2, is that many samples a second: on a descriptor
/// (it read as 88200) and on a sound slot (it fell through to the 48 kHz default).
#[test]
fn an_unreduced_whole_sample_rate_is_an_audio_rate() {
    let mut root = picture_clocked_sound(44_100);
    let d = sound_descriptor(&mut root);
    d.props.retain(|(p, _)| *p != pid::AUDIO_SAMPLING_RATE);
    d.set(pid::SAMPLE_RATE, Value::Data(store::rational(88_200, 2)));
    let (doc, report) = read_with_report(&root);
    assert!(!report.mentions("48 kHz assumed"), "{report}");
    assert_eq!(sound_rate(&doc), 44_100);
    assert_eq!(doc.compositions[0].sample_rate, 44_100);

    let mut root = picture_clocked_sound(25);
    for comp in compositions_mut(strong_mut(&mut root, pid::ROOT_HEADER)) {
        for slot in objs_mut(comp, pid::SLOTS) {
            if slot.strong(pid::SEGMENT).is_some_and(|g| g.weak_key(pid::DATA_DEFINITION) == Some(&ddef::SOUND[..])) {
                slot.set(pid::EDIT_RATE, Value::Data(store::rational(88_200, 2)));
            }
        }
    }
    let (doc, _) = read_with_report(&root);
    assert_eq!(doc.compositions[0].sample_rate, 44_100);
}

/// A nested sequence with no known sample rate is read at an assumed 48 kHz, but that guess
/// doesn't outvote the 44.1 kHz media its parent's own sound clips play.
#[test]
fn a_nested_sequence_with_an_assumed_rate_does_not_set_its_parents_rate() {
    use crate::comp::{CClip, CItem, CKind, CTrack, Composition, Source};
    let r = FrameRate::FPS_25;
    let source = |key: &str, path: Option<&str>, sample_rate: u32, nested: Option<usize>| Source {
        key: key.into(),
        name: path.unwrap_or("S").into(),
        kind: CKind::Sound,
        path: path.map(Into::into),
        channel: None,
        channels: 2,
        file_channels: 2,
        width: 0,
        height: 0,
        frame_rate: r,
        sample_rate,
        bits: 16,
        length: r.tick_of(100),
        offset: Tick::ZERO,
        start_tc: None,
        tc_rate: r,
        embedded: None,
        markers: Vec::new(),
        nested,
    };
    let clip =
        |source: usize, start: i64, len: i64| CItem::Clip(CClip { len: r.tick_of(len), source, start: r.tick_of(start), gain: None, name: String::new() });
    let composition = |name: &str, items: Vec<CItem>| Composition {
        name: name.into(),
        rate: r,
        sample_rate: 25,
        width: 1920,
        height: 1080,
        start_tc: 0,
        drop: false,
        tracks: vec![CTrack { kind: CKind::Sound, name: "A1".into(), number: 1, channels: 2, items }],
        markers: Vec::new(),
    };
    // "S" plays media whose only rate is the picture rate, so its own rate is assumed; "Outer"
    // plays the 44.1 kHz media once and "S" twice
    let media = source("item:1", Some("/m/a.wav"), 44_100, None);
    let unknown = source("item:2", Some("/m/b.wav"), 25, None);
    let mut nest = source("seq:2", None, 25, Some(0));
    nest.length = r.tick_of(40);
    let inner = composition("S", vec![clip(1, 0, 40)]);
    let outer = composition("Outer", vec![clip(0, 0, 20), clip(2, 0, 20), clip(2, 20, 20)]);
    let doc = comp::Document { compositions: vec![outer], sources: vec![media, unknown, nest], nested: vec![inner] };
    let mut root = store::read(&write::write(&doc, filmcraft_cfb::Version::V4, &mut Report::default()).unwrap()).unwrap();
    let header = strong_mut(&mut root, pid::ROOT_HEADER);
    as_if_written_elsewhere(header);
    for c in compositions_mut(header) {
        c.props.retain(|(p, _)| *p != pid::MOB_USER_COMMENTS);
    }
    let (doc, report) = read_with_report(&root);
    assert_eq!(doc.nested.len(), 1, "{report}");
    assert!(report.mentions("48 kHz assumed"), "the nested sequence's rate is assumed: {report}");
    assert_eq!(doc.compositions[0].sample_rate, 44_100, "{report}");
}

/// A whole stereo clip and one channel of the same file both use file slot 1. They shared one
/// file mob, so other applications read the whole clip as channel 1 and our reader swapped them
/// on a round trip. The whole clip now has its own file mob, whose slot selects no channel
/// (craft-libs a3ee0c9f49).
#[test]
fn linked_stereo_is_distinct_from_a_channel_of_the_same_file() {
    use crate::comp::{CClip, CItem, CKind, CTrack, Composition, Source};
    let r = FrameRate::FPS_25;
    for channels in [[None, Some(0), Some(1)], [Some(0), Some(1), None]] {
        let mut doc = comp::Document::default();
        let mut tracks = Vec::new();
        for (i, channel) in channels.into_iter().enumerate() {
            let exposed = if channel.is_some() { 1 } else { 2 };
            doc.sources.push(Source {
                key: "dialogue".into(),
                name: "dialogue.wav".into(),
                kind: CKind::Sound,
                path: Some("/m/dialogue.wav".into()),
                channel,
                channels: exposed,
                file_channels: 2,
                width: 0,
                height: 0,
                frame_rate: r,
                sample_rate: 48_000,
                bits: 16,
                length: r.tick_of(100),
                offset: Tick::ZERO,
                start_tc: None,
                tc_rate: r,
                embedded: None,
                markers: Vec::new(),
                nested: None,
            });
            let clip = CItem::Clip(CClip { len: r.tick_of(3), source: i, start: r.tick_of(1), gain: None, name: "take".into() });
            tracks.push(CTrack { kind: CKind::Sound, name: format!("A{}", i + 1), number: i as u32 + 1, channels: exposed, items: vec![clip] });
        }
        doc.compositions.push(Composition {
            name: "Cut".into(),
            rate: r,
            sample_rate: 48_000,
            width: 1920,
            height: 1080,
            start_tc: 0,
            drop: false,
            tracks,
            markers: Vec::new(),
        });
        let bytes = write::write(&doc, filmcraft_cfb::Version::V4, &mut Report::default()).unwrap();
        // two file mobs: the whole file, with no channel selected, and the two channels
        let root = store::read(&bytes).unwrap();
        let mobs = root.strong(pid::ROOT_HEADER).unwrap().strong(pid::CONTENT).unwrap().objs(pid::MOBS);
        let files: Vec<&Obj> = mobs.iter().filter(|m| m.strong(pid::ESSENCE_DESCRIPTION).is_some_and(|d| d.class == cls::PCM_DESCRIPTOR)).collect();
        assert_eq!(files.len(), 2, "{channels:?}");
        let physical = |m: &Obj| m.objs(pid::SLOTS).iter().map(|s| s.u32(pid::PHYSICAL_TRACK_NUMBER)).collect::<Vec<_>>();
        let mut slots: Vec<Vec<Option<u32>>> = files.iter().copied().map(physical).collect();
        slots.sort();
        assert_eq!(slots, [vec![None], vec![Some(1), Some(2)]], "{channels:?}");
        // and each track reads back with the channels it was written with
        let back = read::read(&bytes, &mut Report::default()).unwrap();
        let got: Vec<Option<u32>> = back.compositions[0]
            .tracks
            .iter()
            .map(|t| match t.items.first() {
                Some(CItem::Clip(c)) => back.sources[c.source].channel,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(got, channels, "round trip");
    }
}
