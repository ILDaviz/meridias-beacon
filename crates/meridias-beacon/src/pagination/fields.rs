//! Pagination result builders: [`PaginatorField`], [`SimplePaginatorField`],
//! [`ConnectionField`], [`ZeroPerPagePaginator`], and [`ZeroPerPageLengthAwarePaginator`].

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::error::Result;
use crate::execution::ResolvedValue;

use super::cursor::Cursor;
use super::types::{PaginationArgs, PaginationType};

/// Metadata payload for `PaginatorInfo` (`PaginationType::Paginator`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatorInfo {
    /// Number of items in the current page.
    pub count: usize,
    /// 1-based index of the current page.
    pub current_page: usize,
    /// 1-based index of the first item in the current page (`None` when empty).
    pub first_item: Option<usize>,
    /// Whether there are more pages after `current_page`.
    pub has_more_pages: bool,
    /// 1-based index of the last item in the current page (`None` when empty).
    pub last_item: Option<usize>,
    /// 1-based index of the last available page.
    pub last_page: usize,
    /// Items requested per page.
    pub per_page: usize,
    /// Total matching items across all pages.
    pub total: usize,
}

impl PaginatorInfo {
    /// Converts this metadata struct into a [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_resolved_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert("count".to_owned(), ResolvedValue::from(self.count as i64));
        map.insert(
            "currentPage".to_owned(),
            ResolvedValue::from(self.current_page as i64),
        );
        map.insert(
            "firstItem".to_owned(),
            self.first_item
                .map_or(ResolvedValue::Null, |v| ResolvedValue::from(v as i64)),
        );
        map.insert(
            "hasMorePages".to_owned(),
            ResolvedValue::from(self.has_more_pages),
        );
        map.insert(
            "lastItem".to_owned(),
            self.last_item
                .map_or(ResolvedValue::Null, |v| ResolvedValue::from(v as i64)),
        );
        map.insert(
            "lastPage".to_owned(),
            ResolvedValue::from(self.last_page as i64),
        );
        map.insert(
            "perPage".to_owned(),
            ResolvedValue::from(self.per_page as i64),
        );
        map.insert("total".to_owned(), ResolvedValue::from(self.total as i64));
        ResolvedValue::Map(map)
    }
}

/// Metadata payload for `SimplePaginatorInfo` (`PaginationType::Simple`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimplePaginatorInfo {
    /// Number of items in the current page.
    pub count: usize,
    /// 1-based index of the current page.
    pub current_page: usize,
    /// 1-based index of the first item in the current page (`None` when empty).
    pub first_item: Option<usize>,
    /// 1-based index of the last item in the current page (`None` when empty).
    pub last_item: Option<usize>,
    /// Items requested per page.
    pub per_page: usize,
    /// Whether there are more items beyond this page.
    pub has_more_pages: bool,
}

impl SimplePaginatorInfo {
    /// Converts this metadata struct into a [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_resolved_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert("count".to_owned(), ResolvedValue::from(self.count as i64));
        map.insert(
            "currentPage".to_owned(),
            ResolvedValue::from(self.current_page as i64),
        );
        map.insert(
            "firstItem".to_owned(),
            self.first_item
                .map_or(ResolvedValue::Null, |v| ResolvedValue::from(v as i64)),
        );
        map.insert(
            "lastItem".to_owned(),
            self.last_item
                .map_or(ResolvedValue::Null, |v| ResolvedValue::from(v as i64)),
        );
        map.insert(
            "perPage".to_owned(),
            ResolvedValue::from(self.per_page as i64),
        );
        map.insert(
            "hasMorePages".to_owned(),
            ResolvedValue::from(self.has_more_pages),
        );
        ResolvedValue::Map(map)
    }
}

/// Metadata payload for Relay `PageInfo` (`PaginationType::Connection`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    /// Whether more items exist after `end_cursor`.
    pub has_next_page: bool,
    /// Whether more items exist before `start_cursor`.
    pub has_previous_page: bool,
    /// Cursor of the first edge in this page.
    pub start_cursor: Option<String>,
    /// Cursor of the last edge in this page.
    pub end_cursor: Option<String>,
    /// Total matching items across the connection.
    pub total: usize,
    /// Number of edges in this page.
    pub count: usize,
    /// 1-based current page index.
    pub current_page: usize,
    /// 1-based last available page index.
    pub last_page: usize,
}

impl PageInfo {
    /// Converts this metadata struct into a [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_resolved_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert(
            "hasNextPage".to_owned(),
            ResolvedValue::from(self.has_next_page),
        );
        map.insert(
            "hasPreviousPage".to_owned(),
            ResolvedValue::from(self.has_previous_page),
        );
        map.insert(
            "startCursor".to_owned(),
            self.start_cursor
                .as_ref()
                .map_or(ResolvedValue::Null, |c| ResolvedValue::from(c.clone())),
        );
        map.insert(
            "endCursor".to_owned(),
            self.end_cursor
                .as_ref()
                .map_or(ResolvedValue::Null, |c| ResolvedValue::from(c.clone())),
        );
        map.insert("total".to_owned(), ResolvedValue::from(self.total as i64));
        map.insert("count".to_owned(), ResolvedValue::from(self.count as i64));
        map.insert(
            "currentPage".to_owned(),
            ResolvedValue::from(self.current_page as i64),
        );
        map.insert(
            "lastPage".to_owned(),
            ResolvedValue::from(self.last_page as i64),
        );
        ResolvedValue::Map(map)
    }
}

/// Zero-per-page simple paginator (`first: 0`, no total query, empty `data`).
///
/// Mirrors `Nuwave\Lighthouse\Pagination\ZeroPerPagePaginator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroPerPagePaginator {
    /// Requested 1-based page number.
    pub current_page: usize,
}

impl ZeroPerPagePaginator {
    /// Creates a [`ZeroPerPagePaginator`] for `current_page`.
    #[must_use]
    pub const fn new(current_page: usize) -> Self {
        Self {
            current_page: if current_page == 0 { 1 } else { current_page },
        }
    }

    /// Builds the [`SimplePaginatorInfo`] metadata.
    #[must_use]
    pub const fn paginator_info(&self) -> SimplePaginatorInfo {
        SimplePaginatorInfo {
            count: 0,
            current_page: self.current_page,
            first_item: None,
            last_item: None,
            per_page: 0,
            has_more_pages: false,
        }
    }

    /// Serializes this zero-per-page simple paginator into a [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_resolved_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert(
            "paginatorInfo".to_owned(),
            self.paginator_info().to_resolved_value(),
        );
        map.insert("data".to_owned(), ResolvedValue::List(Vec::new()));
        ResolvedValue::Map(map)
    }
}

/// Zero-per-page length-aware paginator (`first: 0` with accurate `total` and empty `data`/`edges`).
///
/// Mirrors `Nuwave\Lighthouse\Pagination\ZeroPerPageLengthAwarePaginator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroPerPageLengthAwarePaginator {
    /// Total matching items (fetched via `COUNT(*)` without loading any rows).
    pub total: usize,
    /// Requested 1-based page number.
    pub current_page: usize,
}

impl ZeroPerPageLengthAwarePaginator {
    /// Creates a [`ZeroPerPageLengthAwarePaginator`] with `total` and `current_page`.
    #[must_use]
    pub const fn new(total: usize, current_page: usize) -> Self {
        Self {
            total,
            current_page: if current_page == 0 { 1 } else { current_page },
        }
    }

    /// Builds [`PaginatorInfo`] for `PaginationType::Paginator`.
    #[must_use]
    pub const fn paginator_info(&self) -> PaginatorInfo {
        PaginatorInfo {
            count: 0,
            current_page: self.current_page,
            first_item: None,
            has_more_pages: false,
            last_item: None,
            last_page: 1,
            per_page: 0,
            total: self.total,
        }
    }

    /// Builds [`PageInfo`] for `PaginationType::Connection`.
    #[must_use]
    pub const fn page_info(&self) -> PageInfo {
        PageInfo {
            has_next_page: false,
            has_previous_page: false,
            start_cursor: None,
            end_cursor: None,
            total: self.total,
            count: 0,
            current_page: self.current_page,
            last_page: 1,
        }
    }

    /// Serializes into a `*Paginator` [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_paginator_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert(
            "paginatorInfo".to_owned(),
            self.paginator_info().to_resolved_value(),
        );
        map.insert("data".to_owned(), ResolvedValue::List(Vec::new()));
        ResolvedValue::Map(map)
    }

    /// Serializes into a `*Connection` [`ResolvedValue::Map`].
    #[must_use]
    pub fn to_connection_value(&self) -> ResolvedValue {
        let mut map = BTreeMap::new();
        map.insert("pageInfo".to_owned(), self.page_info().to_resolved_value());
        map.insert("edges".to_owned(), ResolvedValue::List(Vec::new()));
        ResolvedValue::Map(map)
    }
}

/// Builder for `*Paginator` GraphQL responses (`paginatorInfo` + `data`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PaginatorField;

impl PaginatorField {
    /// Builds a `*Paginator` [`ResolvedValue::Map`] from a fetched page of `items`.
    #[must_use]
    pub fn build(
        items: Vec<ResolvedValue>,
        total: usize,
        per_page: usize,
        current_page: usize,
    ) -> ResolvedValue {
        if per_page == 0 {
            return ZeroPerPageLengthAwarePaginator::new(total, current_page).to_paginator_value();
        }

        let current_page = current_page.max(1);
        let count = items.len();
        let last_page = if total == 0 {
            1
        } else {
            total.div_ceil(per_page)
        };
        let (first_item, last_item) = if count == 0 {
            (None, None)
        } else {
            let start = (current_page - 1) * per_page + 1;
            (Some(start), Some(start + count - 1))
        };

        let info = PaginatorInfo {
            count,
            current_page,
            first_item,
            has_more_pages: current_page < last_page,
            last_item,
            last_page,
            per_page,
            total,
        };

        let mut map = BTreeMap::new();
        map.insert("paginatorInfo".to_owned(), info.to_resolved_value());
        map.insert("data".to_owned(), ResolvedValue::List(items));
        ResolvedValue::Map(map)
    }
}

/// Builder for `*SimplePaginator` GraphQL responses (`paginatorInfo` + `data`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SimplePaginatorField;

impl SimplePaginatorField {
    /// Builds a `*SimplePaginator` [`ResolvedValue::Map`] from a fetched page of `items`.
    #[must_use]
    pub fn build(
        items: Vec<ResolvedValue>,
        has_more_pages: bool,
        per_page: usize,
        current_page: usize,
    ) -> ResolvedValue {
        if per_page == 0 {
            return ZeroPerPagePaginator::new(current_page).to_resolved_value();
        }

        let current_page = current_page.max(1);
        let count = items.len();
        let (first_item, last_item) = if count == 0 {
            (None, None)
        } else {
            let start = (current_page - 1) * per_page + 1;
            (Some(start), Some(start + count - 1))
        };

        let info = SimplePaginatorInfo {
            count,
            current_page,
            first_item,
            last_item,
            per_page,
            has_more_pages,
        };

        let mut map = BTreeMap::new();
        map.insert("paginatorInfo".to_owned(), info.to_resolved_value());
        map.insert("data".to_owned(), ResolvedValue::List(items));
        ResolvedValue::Map(map)
    }
}

/// Builder for Relay `*Connection` GraphQL responses (`pageInfo` + `edges`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionField;

impl ConnectionField {
    /// Builds a `*Connection` [`ResolvedValue::Map`] from `items` starting at `start_offset`.
    ///
    /// If a node exposes a `pivot` field (e.g. from `@belongsToMany` / `@morphToMany`),
    /// the pivot value is also attached onto the edge map so custom edge types (`edges { pivot { ... } node { ... } }`)
    /// resolve seamlessly!
    #[must_use]
    pub fn build(
        items: Vec<ResolvedValue>,
        start_offset: usize,
        total: usize,
        per_page: usize,
        current_page: usize,
        has_next_page: bool,
        has_previous_page: bool,
    ) -> ResolvedValue {
        if per_page == 0 {
            return ZeroPerPageLengthAwarePaginator::new(total, current_page).to_connection_value();
        }

        let count = items.len();
        let last_page = if total == 0 {
            1
        } else {
            total.div_ceil(per_page)
        };
        let start_cursor = if count > 0 {
            Some(Cursor::encode(start_offset))
        } else {
            None
        };
        let end_cursor = if count > 0 {
            Some(Cursor::encode(start_offset + count - 1))
        } else {
            None
        };

        let page_info = PageInfo {
            has_next_page,
            has_previous_page,
            start_cursor,
            end_cursor,
            total,
            count,
            current_page: current_page.max(1),
            last_page,
        };

        let mut edges = Vec::with_capacity(count);
        for (idx, node) in items.into_iter().enumerate() {
            let cursor = Cursor::encode(start_offset + idx);
            let mut edge = BTreeMap::new();
            edge.insert("cursor".to_owned(), ResolvedValue::from(cursor));

            // Surface pivot attributes onto the edge itself (both `edge.pivot` and top-level pivot fields
            // for custom Relay `edgeType` definitions).
            if let ResolvedValue::Object(ref obj) = node
                && let Ok(Some(pivot_val)) = obj.resolve_field("pivot")
            {
                if let ResolvedValue::Map(ref pivot_fields) = pivot_val {
                    for (k, v) in pivot_fields {
                        edge.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                edge.insert("pivot".to_owned(), pivot_val);
            }

            edge.insert("node".to_owned(), node);
            edges.push(ResolvedValue::Map(edge));
        }

        let mut map = BTreeMap::new();
        map.insert("pageInfo".to_owned(), page_info.to_resolved_value());
        map.insert("edges".to_owned(), ResolvedValue::List(edges));
        ResolvedValue::Map(map)
    }

    /// Builds a `*Connection` [`ResolvedValue::Map`] from pre-encoded `(cursor, node)` pairs
    /// (used by opt-in keyset cursor pagination).
    #[must_use]
    pub fn build_with_cursors(
        items: Vec<(String, ResolvedValue)>,
        total: usize,
        per_page: usize,
        current_page: usize,
        has_next_page: bool,
        has_previous_page: bool,
    ) -> ResolvedValue {
        if per_page == 0 {
            return ZeroPerPageLengthAwarePaginator::new(total, current_page).to_connection_value();
        }

        let count = items.len();
        let last_page = if total == 0 {
            1
        } else {
            total.div_ceil(per_page)
        };
        let start_cursor = items.first().map(|(c, _)| c.clone());
        let end_cursor = items.last().map(|(c, _)| c.clone());

        let page_info = PageInfo {
            has_next_page,
            has_previous_page,
            start_cursor,
            end_cursor,
            total,
            count,
            current_page: current_page.max(1),
            last_page,
        };

        let mut edges = Vec::with_capacity(count);
        for (cursor, node) in items {
            let mut edge = BTreeMap::new();
            edge.insert("cursor".to_owned(), ResolvedValue::from(cursor));

            if let ResolvedValue::Object(ref obj) = node
                && let Ok(Some(pivot_val)) = obj.resolve_field("pivot")
            {
                if let ResolvedValue::Map(ref pivot_fields) = pivot_val {
                    for (k, v) in pivot_fields {
                        edge.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                edge.insert("pivot".to_owned(), pivot_val);
            }

            edge.insert("node".to_owned(), node);
            edges.push(ResolvedValue::Map(edge));
        }

        let mut map = BTreeMap::new();
        map.insert("pageInfo".to_owned(), page_info.to_resolved_value());
        map.insert("edges".to_owned(), ResolvedValue::List(edges));
        ResolvedValue::Map(map)
    }
}

/// Paginates an in-memory collection of [`ResolvedValue`]s according to `args`.
///
/// Used by batched relation pagination (`PaginatedModelsLoader`) and custom builders.
pub fn paginate_slice(
    all_items: Vec<ResolvedValue>,
    args: &PaginationArgs,
) -> Result<ResolvedValue> {
    let total = all_items.len();

    if args.is_unlimited() {
        let per_page = total.max(1);
        return Ok(match args.pagination_type {
            PaginationType::Paginator => PaginatorField::build(all_items, total, per_page, 1),
            PaginationType::Simple => SimplePaginatorField::build(all_items, false, per_page, 1),
            PaginationType::Connection => {
                ConnectionField::build(all_items, 0, total, per_page, 1, false, false)
            }
        });
    }

    if args.is_zero_per_page() {
        return Ok(match args.pagination_type {
            PaginationType::Simple => ZeroPerPagePaginator::new(args.page).to_resolved_value(),
            PaginationType::Paginator => {
                ZeroPerPageLengthAwarePaginator::new(total, args.page).to_paginator_value()
            }
            PaginationType::Connection => {
                ZeroPerPageLengthAwarePaginator::new(total, args.page).to_connection_value()
            }
        });
    }

    let window = args.resolve_window(Some(total))?;
    let start = window.offset.min(total);
    let end = start.saturating_add(window.limit).min(total);
    let page_items: Vec<ResolvedValue> = all_items.into_iter().skip(start).take(end - start).collect();

    Ok(match args.pagination_type {
        PaginationType::Paginator => {
            PaginatorField::build(page_items, total, args.per_page(), window.current_page)
        }
        PaginationType::Simple => {
            let has_more = end < total;
            SimplePaginatorField::build(page_items, has_more, args.per_page(), window.current_page)
        }
        PaginationType::Connection => {
            let has_next = end < total;
            let has_prev = start > 0;
            ConnectionField::build(
                page_items,
                start,
                total,
                args.per_page(),
                window.current_page,
                has_next,
                has_prev,
            )
        }
    })
}

/// Converts a `serde_json::Value` array (or object) into a list of [`ResolvedValue`]s.
#[must_use]
pub fn json_list_to_resolved(value: JsonValue) -> Vec<ResolvedValue> {
    match value {
        JsonValue::Array(items) => items.into_iter().map(ResolvedValue::from_json).collect(),
        JsonValue::Null => Vec::new(),
        other => vec![ResolvedValue::from_json(other)],
    }
}
