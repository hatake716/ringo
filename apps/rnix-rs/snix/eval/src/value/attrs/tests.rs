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
