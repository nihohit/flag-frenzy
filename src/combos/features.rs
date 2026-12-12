use super::Combos;
use crate::{
    config::{Config, Rule},
    intern::{FeatureKey, FeatureStorage},
};

/// Yields the combinations of features that should be checked.
///
/// If `chunk` is given, as `(chunk, total_chunks)`, only the combinations that belong to that
/// feature chunk are yielded. Combinations are handed out round-robin after filtering, so that
/// every chunk gets a similar number and mix of small and large combinations.
pub fn feature_combos<'a>(
    storage: &'a FeatureStorage,
    config: Config<'_>,
    chunk: Option<(usize, usize)>,
) -> impl Iterator<Item = Box<[FeatureKey]>> + 'a {
    let total_features = storage.len();
    let mut all_keys: Box<[_]> = storage.keys().collect();

    // Keys are hashes from a randomly seeded hasher, so their order differs between runs. Chunking
    // needs every run to yield combinations in the same order, so sort them by feature name.
    if chunk.is_some() {
        all_keys.sort_unstable_by_key(|&key| storage.get(key));
    }

    let max_k = config
        .max_combo_size()
        .unwrap_or(total_features)
        .min(total_features);

    let rules: Box<[_]> = config
        .rules()
        .iter()
        .cloned() // TODO: Do not clone this.
        .map(|r| Rule::from_schema(r, storage))
        .collect();

    (0..=max_k)
        // Flatten all combinations of `(n: total_features, k: 0..=max_k)`.
        .flat_map(move |k| Combos::new(total_features, k))
        // Convert arrays of `usize` indices to actual `FeatureKey`s.
        .map(move |feature_indices| {
            let mut feature_keys = Vec::with_capacity(feature_indices.len());

            for &i in feature_indices.iter() {
                feature_keys.push(all_keys[i]);
            }

            feature_keys.into_boxed_slice()
        })
        // Only yield combinations that pass all rules for this crate.
        .filter(move |combo| rules.iter().all(|r| r.validate(combo)))
        // Only yield combinations that don't contain dependencies.
        .filter(move |combo| {
            combo.iter().all(|key| {
                combo
                    .iter()
                    .all(|other_key| !storage.is_dependency(*key, *other_key))
            })
        })
        // Only yield combinations in the selected chunk.
        .enumerate()
        .filter(move |(i, _)| match chunk {
            Some((chunk, total_chunks)) => i % total_chunks == chunk,
            None => true,
        })
        .map(|(_, combo)| combo)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use crate::{
        config::{
            schema::{self, FeatureSet, TrueOrFeatureSet},
            WorkspaceConfig,
        },
        intern::intern_features,
    };

    use super::feature_combos;

    #[test]
    fn test_filter_dependencies() {
        let mut features_map = HashMap::new();
        features_map.insert("foo".to_string(), Vec::new());
        features_map.insert("bar".to_string(), vec!["foo".to_string()]);
        features_map.insert("foobar".to_string(), vec!["bar".to_string()]);
        features_map.insert("unrelated".to_string(), Vec::new());

        let schema_config = crate::config::schema::Config {
            max_combo_size: Some(3),
            skip_optional_deps: None,
            rules: vec![],
        };
        let workspace_config = WorkspaceConfig::new(HashMap::new(), schema_config);
        let storage = intern_features(features_map, workspace_config.get(""));

        let mut combos: Vec<_> = feature_combos(&storage, workspace_config.get("foo"), None)
            .map(|combo| {
                let mut vec = combo
                    .iter()
                    .map(|key| storage.get(*key).unwrap())
                    .collect::<Vec<_>>();
                vec.sort();
                vec
            })
            .collect();
        combos.sort();

        let mut expected = vec![
            vec![],
            vec!["foo"],
            vec!["bar"],
            vec!["unrelated"],
            vec!["foobar"],
            vec!["unrelated", "foo"],
            vec!["unrelated", "bar"],
            vec!["unrelated", "foobar"],
        ];
        for combo in &mut expected {
            combo.sort();
        }
        expected.sort();

        assert_eq!(combos, expected);
    }

    #[test]
    fn chunked_order_is_deterministic() {
        // Each `FeatureStorage` gets a different random hasher, so the interned keys differ between
        // the two, but with chunking the yielded feature names must be in the same order.
        let names_in_order = || {
            let features_map = (0..8)
                .map(|i| (format!("feature{i}"), Vec::new()))
                .collect::<HashMap<_, _>>();
            let workspace_config = WorkspaceConfig::new(
                HashMap::new(),
                crate::config::schema::Config {
                    max_combo_size: Some(3),
                    skip_optional_deps: None,
                    rules: vec![],
                },
            );
            let storage = intern_features(features_map, workspace_config.get(""));

            feature_combos(&storage, workspace_config.get(""), Some((0, 1)))
                .map(|combo| {
                    combo
                        .iter()
                        .map(|key| storage.get(*key).unwrap().to_string())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };

        let first = names_in_order();
        for _ in 0..10 {
            assert_eq!(first, names_in_order());
        }
    }

    /// Returns the feature names of every combination in the given feature chunk, using a fresh
    /// [`FeatureStorage`](crate::intern::FeatureStorage) so that each call simulates a separate run.
    fn chunk_names(chunk: Option<(usize, usize)>) -> Vec<Vec<String>> {
        let mut features_map: HashMap<_, _> = (0..8)
            .map(|i| (format!("feature{i}"), Vec::new()))
            .collect();
        // Combinations containing both `feature1` and `feature0` are filtered as dependencies.
        features_map.insert("feature1".to_string(), vec!["feature0".to_string()]);

        let crate_config = schema::Config {
            max_combo_size: Some(3),
            skip_optional_deps: None,
            // Combinations containing `feature7` are filtered by a rule.
            rules: vec![schema::Rule {
                when: TrueOrFeatureSet::True,
                require: None,
                forbid: Some(TrueOrFeatureSet::FeatureSet(FeatureSet::One(
                    "feature7".to_string(),
                ))),
            }],
        };
        let workspace_config = WorkspaceConfig::new(
            HashMap::from([("test".to_string(), crate_config.into())]),
            schema::Config::default(),
        );
        let config = workspace_config.get("test");
        let storage = intern_features(features_map, config);

        feature_combos(&storage, config, chunk)
            .map(|combo| {
                // Sort the names, since without chunking they are in random order.
                let mut names: Vec<_> = combo
                    .iter()
                    .map(|key| storage.get(*key).unwrap().to_string())
                    .collect();
                names.sort();
                names
            })
            .collect()
    }

    #[test]
    fn feature_chunks_partition_combos() {
        let all = chunk_names(None);
        let total_chunks = 4;
        // The filters ran before chunking, and the total isn't divisible by the chunk count, so
        // uneven chunk sizes are exercised.
        assert!(all
            .iter()
            .all(|combo| !combo.contains(&"feature7".to_string())));
        assert_ne!(all.len() % total_chunks, 0);

        let chunks: Vec<_> = (0..total_chunks)
            .map(|chunk| chunk_names(Some((chunk, total_chunks))))
            .collect();

        // Every chunk gets an even share of the combinations that are actually checked.
        let sizes: Vec<_> = chunks.iter().map(Vec::len).collect();
        let (min, max) = (sizes.iter().min().unwrap(), sizes.iter().max().unwrap());
        assert!(max - min <= 1, "uneven chunk sizes: {sizes:?}");

        // Together, the chunks check every combination exactly once.
        let mut seen = HashSet::new();
        for combo in chunks.into_iter().flatten() {
            assert!(
                seen.insert(combo.clone()),
                "{combo:?} is in more than one chunk"
            );
        }
        assert_eq!(seen, all.into_iter().collect::<HashSet<_>>());
    }

    #[test]
    fn single_feature_chunk_is_everything() {
        // Without chunking the order is random, so compare the combinations as sets.
        let all: HashSet<_> = chunk_names(None).into_iter().collect();
        let single_chunk = chunk_names(Some((0, 1)));
        assert_eq!(single_chunk.len(), all.len());
        assert_eq!(single_chunk.into_iter().collect::<HashSet<_>>(), all);
    }
}
