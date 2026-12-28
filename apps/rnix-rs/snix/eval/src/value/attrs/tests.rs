use bstr::B;

use super::*;

#[test]
fn test_empty_attrs() {
    let attrs = NixAttrs::construct(0, vec![], &[])
        .expect("empty attr construction should succeed")
        .unwrap();

    assert!(
        matches!(attrs.0.as_ref(), AttrsRep::Empty),
        "empty attribute set should use optimised representation"
    );
}

#[test]
fn test_simple_attrs() {
    let attrs = NixAttrs::construct(1, vec![Value::from("key"), Value::from("value")], &[])
        .expect("simple attr construction should succeed")
        .unwrap();

    assert!(
        matches!(attrs.0.as_ref(), AttrsRep::Map { .. }),
        "simple attribute set should use map representation",
    )
}

#[test]
fn test_kv_attrs() {
    let name_val = Value::from("name");
    let value_val = Value::from("value");
    let meaning_val = Value::from("meaning");
    let forty_two_val = Value::Integer(42);

    let kv_attrs = NixAttrs::construct(
        2,
        vec![
            value_val,
            forty_two_val.clone(),
            name_val,
            meaning_val.clone(),
        ],
        &[],
    )
    .expect("constructing K/V pair attrs should succeed")
    .unwrap();

    match kv_attrs.0.as_ref() {
        AttrsRep::KV { name, value }
            if name.to_str().unwrap() == meaning_val.to_str().unwrap()
                || value.to_str().unwrap() == forty_two_val.to_str().unwrap() => {}

        _ => panic!("K/V attribute set should use optimised representation, but got {kv_attrs:?}"),
    }
}

#[test]
fn test_empty_attrs_iter() {
    let attrs = NixAttrs::construct(0, vec![], &[]).unwrap().unwrap();
    assert!(attrs.iter().next().is_none());
}

#[test]
fn test_kv_attrs_iter() {
    let name_val = Value::from("name");
    let value_val = Value::from("value");
    let meaning_val = Value::from("meaning");
    let forty_two_val = Value::Integer(42);

    let kv_attrs = NixAttrs::construct(
        2,
        vec![
            value_val,
            forty_two_val.clone(),
            name_val,
            meaning_val.clone(),
        ],
        &[],
    )
    .expect("constructing K/V pair attrs should succeed")
    .unwrap();

    let mut iter = kv_attrs.iter().collect::<Vec<_>>().into_iter();
    let (k, v) = iter.next().unwrap();
    assert!(*k == *NAME);
    assert!(v.to_str().unwrap() == meaning_val.to_str().unwrap());
    let (k, v) = iter.next().unwrap();
    assert!(*k == *VALUE);
    assert!(v.as_int().unwrap() == forty_two_val.as_int().unwrap());
    assert!(iter.next().is_none());
}

#[test]
fn test_map_attrs_iter() {
    let attrs = NixAttrs::construct(1, vec![Value::from("key"), Value::from("value")], &[])
        .expect("simple attr construction should succeed")
        .unwrap();

    let mut iter = attrs.iter().collect::<Vec<_>>().into_iter();
    let (k, v) = iter.next().unwrap();
    assert!(k == &NixString::from("key"));
    assert_eq!(v.to_str().unwrap(), B("value"));
    assert!(iter.next().is_none());
}

#[test]
fn test_update_small_lhs_into_large_rhs_preserves_pos_semantics() {
    use codemap::CodeMap;

    let mut map = CodeMap::new();
    let file = map.add_file("test.nix".into(), "abcdef".into());
    let span_a = file.span.subspan(0, 1);
    let span_b = file.span.subspan(1, 2);
    let span_rhs_override = file.span.subspan(2, 3);

    let mut lhs_attrs = FxHashMap::default();
    lhs_attrs.insert("only_lhs".into(), Value::Integer(1));
    lhs_attrs.insert("overridden_no_rhs_pos".into(), Value::Integer(2));
    lhs_attrs.insert("overridden_with_rhs_pos".into(), Value::Integer(3));
    let mut lhs_pos = FxHashMap::default();
    lhs_pos.insert("only_lhs".into(), span_a);
    lhs_pos.insert("overridden_no_rhs_pos".into(), span_b);
    lhs_pos.insert("overridden_with_rhs_pos".into(), span_a);
    let lhs = NixAttrs::from(AttrsRep::Map {
        attrs: lhs_attrs,
        pos: Some(Box::new(lhs_pos)),
        sorted_keys: OnceCell::new(),
    });

    // Make RHS larger than LHS (`m1.len() < m2.len()`), hitting the small-LHS merge branch.
    let mut rhs_attrs = FxHashMap::default();
    rhs_attrs.insert("overridden_no_rhs_pos".into(), Value::Integer(20));
    rhs_attrs.insert("overridden_with_rhs_pos".into(), Value::Integer(30));
    rhs_attrs.insert("extra1".into(), Value::Integer(1));
    rhs_attrs.insert("extra2".into(), Value::Integer(2));
    rhs_attrs.insert("extra3".into(), Value::Integer(3));
    let mut rhs_pos = FxHashMap::default();
    rhs_pos.insert("overridden_with_rhs_pos".into(), span_rhs_override);
    let rhs = NixAttrs::from(AttrsRep::Map {
        attrs: rhs_attrs,
        pos: Some(Box::new(rhs_pos)),
        sorted_keys: OnceCell::new(),
    });

    let merged = lhs.update(rhs);
    assert_eq!(merged.select("only_lhs").unwrap().as_int().unwrap(), 1);
    assert_eq!(merged.select("overridden_no_rhs_pos").unwrap().as_int().unwrap(), 20);
    assert_eq!(merged.select("overridden_with_rhs_pos").unwrap().as_int().unwrap(), 30);
    match merged.0.as_ref() {
        AttrsRep::Map { pos: Some(pos), .. } => {
            assert_eq!(pos.get(&NixString::from("only_lhs")), Some(&span_a));
            assert_eq!(pos.get(&NixString::from("overridden_no_rhs_pos")), None);
            assert_eq!(
                pos.get(&NixString::from("overridden_with_rhs_pos")),
                Some(&span_rhs_override)
            );
        }
        other => panic!("unexpected attrs rep: {other:?}"),
    }
}

#[test]
fn test_update_shared_rc_preserves_values_and_pos_both_directions() {
    use codemap::CodeMap;

    let mut map = CodeMap::new();
    let file = map.add_file("shared.nix".into(), "abcdef".into());
    let span_l1 = file.span.subspan(0, 1);
    let span_l2 = file.span.subspan(1, 2);
    let span_r1 = file.span.subspan(2, 3);
    let span_r2 = file.span.subspan(3, 4);

    let mut small_attrs = FxHashMap::default();
    small_attrs.insert("shared".into(), Value::Integer(1));
    small_attrs.insert("only_small".into(), Value::Integer(2));
    let mut small_pos = FxHashMap::default();
    small_pos.insert("shared".into(), span_l1);
    small_pos.insert("only_small".into(), span_l2);
    let small = NixAttrs::from(AttrsRep::Map {
        attrs: small_attrs,
        pos: Some(Box::new(small_pos)),
        sorted_keys: OnceCell::new(),
    });

    let mut large_attrs = FxHashMap::default();
    large_attrs.insert("shared".into(), Value::Integer(10));
    large_attrs.insert("extra_a".into(), Value::Integer(20));
    large_attrs.insert("extra_b".into(), Value::Integer(30));
    large_attrs.insert("extra_c".into(), Value::Integer(40));
    let mut large_pos = FxHashMap::default();
    large_pos.insert("shared".into(), span_r1);
    large_pos.insert("extra_a".into(), span_r2);
    let large = NixAttrs::from(AttrsRep::Map {
        attrs: large_attrs,
        pos: Some(Box::new(large_pos)),
        sorted_keys: OnceCell::new(),
    });

    // Keep extra clones alive so both `small` and `large` have strong_count > 1.
    let small_pin = small.clone();
    let large_pin = large.clone();

    // Case 1: |lhs| >= |rhs| with shared smaller rhs
    let merged_lhs_big = large.clone().update(small.clone());
    assert_eq!(merged_lhs_big.select("shared").unwrap().as_int().unwrap(), 1);
    assert_eq!(merged_lhs_big.select("only_small").unwrap().as_int().unwrap(), 2);
    assert_eq!(merged_lhs_big.select("extra_a").unwrap().as_int().unwrap(), 20);
    assert_eq!(merged_lhs_big.get_attr_pos("shared"), Some(span_l1));
    assert_eq!(merged_lhs_big.get_attr_pos("only_small"), Some(span_l2));
    assert_eq!(merged_lhs_big.get_attr_pos("extra_a"), Some(span_r2));

    // Case 2: |lhs| < |rhs| with shared smaller lhs
    let merged_rhs_big = small.update(large);
    assert_eq!(merged_rhs_big.select("shared").unwrap().as_int().unwrap(), 10);
    assert_eq!(merged_rhs_big.select("only_small").unwrap().as_int().unwrap(), 2);
    assert_eq!(merged_rhs_big.select("extra_a").unwrap().as_int().unwrap(), 20);
    assert_eq!(merged_rhs_big.get_attr_pos("shared"), Some(span_r1));
    assert_eq!(merged_rhs_big.get_attr_pos("only_small"), Some(span_l2));
    assert_eq!(merged_rhs_big.get_attr_pos("extra_a"), Some(span_r2));

    // Original pinned maps remain untouched.
    assert_eq!(small_pin.select("shared").unwrap().as_int().unwrap(), 1);
    assert_eq!(large_pin.select("shared").unwrap().as_int().unwrap(), 10);
}

#[test]
fn test_overlay_update_pos_iter_sorted_intersect_remove() {
    use codemap::CodeMap;

    let mut map = CodeMap::new();
    let file = map.add_file("overlay.nix".into(), "abcdef".into());
    let s1 = file.span.subspan(0, 1);
    let s2 = file.span.subspan(1, 2);
    let s3 = file.span.subspan(2, 3);

    let mut base_attrs = FxHashMap::default();
    let mut base_pos = FxHashMap::default();
    for i in 0..100 {
        let k: NixString = format!("k{i:03}").into();
        base_attrs.insert(k.clone(), Value::Integer(i));
        base_pos.insert(k, s1);
    }
    let base = NixAttrs::from(AttrsRep::Map {
        attrs: base_attrs,
        pos: Some(Box::new(base_pos)),
        sorted_keys: OnceCell::new(),
    });
    let base_pin = base.clone(); // force strong_count > 1

    let mut d1_attrs = FxHashMap::default();
    d1_attrs.insert("k000".into(), Value::Integer(1000));
    d1_attrs.insert("new_a".into(), Value::Integer(2000));
    let mut d1_pos = FxHashMap::default();
    d1_pos.insert("new_a".into(), s2);
    let d1 = NixAttrs::from(AttrsRep::Map {
        attrs: d1_attrs,
        pos: Some(Box::new(d1_pos)),
        sorted_keys: OnceCell::new(),
    });

    let ov1 = base.update(d1);
    assert!(matches!(ov1.0.as_ref(), AttrsRep::Overlay { depth: 1, .. }));
    assert_eq!(ov1.len(), 101);
    assert_eq!(ov1.select("k000").unwrap().as_int().unwrap(), 1000);
    // Overridden key without rhs pos MUST return None (not base's s1)!
    assert_eq!(ov1.get_attr_pos("k000"), None);
    assert_eq!(ov1.get_attr_pos("k001"), Some(s1));
    assert_eq!(ov1.get_attr_pos("new_a"), Some(s2));

    let ov1_pin = ov1.clone();
    let mut d2_attrs = FxHashMap::default();
    d2_attrs.insert("k000".into(), Value::Integer(9999));
    let mut d2_pos = FxHashMap::default();
    d2_pos.insert("k000".into(), s3);
    let d2 = NixAttrs::from(AttrsRep::Map {
        attrs: d2_attrs,
        pos: Some(Box::new(d2_pos)),
        sorted_keys: OnceCell::new(),
    });
    let ov2 = ov1.update(d2);
    assert!(matches!(ov2.0.as_ref(), AttrsRep::Overlay { depth: 2, .. }));
    assert_eq!(ov2.len(), 101);
    assert_eq!(ov2.select("k000").unwrap().as_int().unwrap(), 9999);
    assert_eq!(ov2.get_attr_pos("k000"), Some(s3));

    // Verify iter_sorted and keys_sorted match strictly.
    let sorted_keys: Vec<_> = ov2.keys_sorted().collect();
    assert_eq!(sorted_keys.len(), 101);
    assert!(sorted_keys.windows(2).all(|w| w[0] < w[1]));
    let sorted_pairs: Vec<_> = ov2.iter_sorted().collect();
    assert_eq!(sorted_pairs.len(), 101);
    assert!(sorted_pairs.windows(2).all(|w| w[0].0 < w[1].0));

    // Verify remove_attrs and intersect.
    let mut rm = FxHashSet::default();
    rm.insert("k000".into());
    rm.insert("new_a".into());
    let removed = ov2.remove_attrs(&rm);
    assert_eq!(removed.len(), 99);
    assert!(removed.select("k000").is_none());
    assert_eq!(removed.get_attr_pos("k001"), Some(s1));

    let inter = base_pin.intersect(&ov2);
    assert_eq!(inter.len(), 100);
    assert_eq!(inter.select("k000").unwrap().as_int().unwrap(), 9999);
    assert_eq!(inter.get_attr_pos("k000"), Some(s3));
    assert_eq!(ov1_pin.select("k000").unwrap().as_int().unwrap(), 1000);
    assert_eq!(base_pin.select("k000").unwrap().as_int().unwrap(), 0);
}
