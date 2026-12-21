//! Pagination types (`PaginationType`, `PaginationArgs`, `PaginationWindow`).

use std::collections::BTreeMap;

use serde_json::Value as JsonValue;

use crate::config::PaginationConfig;
use crate::error::{MeridiasBeaconError, Result};

use super::cursor::Cursor;

/// Relay cursor strategy for `PaginationType::Connection`.
///
/// - [`Self::Offset`] (default): encodes 0-based numeric offsets (`OFFSET N`), preserving
///   100% compatibility with arbitrary page jumps and existing Lighthouse cursors.
/// - [`Self::Keyset`] (opt-in): encodes deterministic `(order_columns..., primary_key)` tuples
///   so forward and backward traversal executes in `O(log N)` with `WHERE` keyset bounds and
///   zero `OFFSET` scan degradation on large tables.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum CursorMode {
    /// Traditional 0-based offset cursor (`OFFSET N`, default).
    #[default]
    Offset,
    /// Opt-in keyset / seek cursor (`(order_cols..., pk)` comparison without `OFFSET`).
    Keyset,
}

impl CursorMode {
    /// Parses a GraphQL or config cursor mode string (`OFFSET` or `KEYSET`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "OFFSET" => Ok(Self::Offset),
            "KEYSET" => Ok(Self::Keyset),
            other => Err(MeridiasBeaconError::directive(format!(
                "Unknown CursorMode `{other}`; expected OFFSET or KEYSET."
            ))),
        }
    }

    /// Returns the GraphQL enum name (`"OFFSET"` or `"KEYSET"`).
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Offset => "OFFSET",
            Self::Keyset => "KEYSET",
        }
    }
}

/// GraphQL pagination strategy matching `nuwave/lighthouse`'s `PaginationType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PaginationType {
    /// Full offset pagination including `total` and `lastPage` (`*Paginator`).
    #[default]
    Paginator,
    /// Lightweight offset pagination without total count (`*SimplePaginator`).
    Simple,
    /// Relay cursor connection pagination (`*Connection` / `*Edge` / `PageInfo`).
    Connection,
}

impl PaginationType {
    /// Parses a GraphQL `PaginationType` enum literal (`PAGINATOR`, `SIMPLE`, `CONNECTION`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "PAGINATOR" => Ok(Self::Paginator),
            "SIMPLE" => Ok(Self::Simple),
            "CONNECTION" => Ok(Self::Connection),
            other => Err(MeridiasBeaconError::directive(format!(
                "Unknown PaginationType `{other}`; expected PAGINATOR, SIMPLE, or CONNECTION."
            ))),
        }
    }

    /// Returns the GraphQL enum name (`"PAGINATOR"`, `"SIMPLE"`, or `"CONNECTION"`).
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Paginator => "PAGINATOR",
            Self::Simple => "SIMPLE",
            Self::Connection => "CONNECTION",
        }
    }
}

/// Computed SQL/slice window resolved from [`PaginationArgs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaginationWindow {
    /// 0-based starting row offset.
    pub offset: usize,
    /// Number of items requested for this page (`0` triggers zero-per-page fast path).
    pub limit: usize,
    /// 1-based page number reported in metadata.
    pub current_page: usize,
    /// Whether this window represents backward (`last` / `before`) Relay pagination.
    pub is_backward: bool,
    /// Whether there are items strictly before `offset`.
    pub has_previous_page: bool,
}

/// Validated pagination arguments extracted from GraphQL field arguments and directive/config defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaginationArgs {
    /// Active pagination type (`Paginator`, `Simple`, or `Connection`).
    pub pagination_type: PaginationType,
    /// Requested page size for forward/offset pagination (`first`).
    pub first: Option<usize>,
    /// 1-based page number for `Paginator` / `Simple` pagination (`page`).
    pub page: usize,
    /// Exclusive start cursor for forward `Connection` pagination (`after`).
    pub after: Option<String>,
    /// Requested page size for backward `Connection` pagination (`last`).
    pub last: Option<usize>,
    /// Exclusive end cursor for backward `Connection` pagination (`before`).
    pub before: Option<String>,
    /// Effective default count (directive override or `PaginationConfig::default_count`).
    pub default_count: Option<usize>,
    /// Effective maximum count (directive override or `PaginationConfig::max_count`).
    pub max_count: Option<usize>,
    /// Whether the caller's GraphQL selection set requires an exact `COUNT(*)` query
    /// (e.g. `paginatorInfo` or `pageInfo { total / lastPage }`). Defaults to `true`.
    pub needs_total: bool,
    /// Cursor mode for `PaginationType::Connection` (`Offset` default, `Keyset` opt-in).
    pub cursor_mode: CursorMode,
    /// Whether unlimited results (`first: null`) are allowed for this field.
    pub allow_unlimited: bool,
}

impl PaginationArgs {
    /// Creates a [`PaginationArgs`] for offset pagination (`PAGINATOR` or `SIMPLE`).
    #[must_use]
    pub const fn offset(pagination_type: PaginationType, first: usize, page: usize) -> Self {
        Self {
            pagination_type,
            first: Some(first),
            page: if page == 0 { 1 } else { page },
            after: None,
            last: None,
            before: None,
            default_count: None,
            max_count: None,
            needs_total: true,
            cursor_mode: CursorMode::Offset,
            allow_unlimited: false,
        }
    }

    /// Creates a [`PaginationArgs`] requesting all items in a single page (`first: null`).
    #[must_use]
    pub const fn unlimited(pagination_type: PaginationType) -> Self {
        Self {
            pagination_type,
            first: None,
            page: 1,
            after: None,
            last: None,
            before: None,
            default_count: None,
            max_count: None,
            needs_total: false,
            cursor_mode: CursorMode::Offset,
            allow_unlimited: true,
        }
    }

    /// Creates a [`PaginationArgs`] for Relay cursor connection pagination.
    #[must_use]
    pub fn connection(
        first: Option<usize>,
        after: Option<String>,
        last: Option<usize>,
        before: Option<String>,
    ) -> Self {
        Self {
            pagination_type: PaginationType::Connection,
            first,
            page: 1,
            after,
            last,
            before,
            default_count: None,
            max_count: None,
            needs_total: true,
            cursor_mode: CursorMode::Offset,
            allow_unlimited: false,
        }
    }

    /// Sets whether an exact `COUNT(*)` query is required for this paginated field.
    #[must_use]
    pub const fn with_needs_total(mut self, needs_total: bool) -> Self {
        self.needs_total = needs_total;
        self
    }

    /// Selects the Relay connection [`CursorMode`] (`Offset` or opt-in `Keyset`).
    #[must_use]
    pub const fn with_cursor_mode(mut self, cursor_mode: CursorMode) -> Self {
        self.cursor_mode = cursor_mode;
        self
    }

    /// Enables or disables unlimited (`first: null`) pagination mode.
    #[must_use]
    pub const fn with_allow_unlimited(mut self, allow_unlimited: bool) -> Self {
        self.allow_unlimited = allow_unlimited;
        self
    }

    /// Extracts and validates [`PaginationArgs`] from coerced GraphQL field arguments,
    /// directive overrides (`defaultCount`, `maxCount`), and global [`PaginationConfig`].
    pub fn from_args(
        pagination_type: PaginationType,
        args: &BTreeMap<String, JsonValue>,
        directive_default_count: Option<usize>,
        directive_max_count: Option<usize>,
        config: &PaginationConfig,
    ) -> Result<Self> {
        Self::from_args_with_options(
            pagination_type,
            args,
            directive_default_count.map(Some),
            directive_max_count.map(Some),
            None,
            config,
        )
    }

    /// Variant of [`Self::from_args`] preserving explicit `null` overrides on `defaultCount` /
    /// `maxCount` and per-directive `allowUnlimited`.
    ///
    /// - `None`: argument omitted on the directive (falls back to `config`).
    /// - `Some(None)`: argument explicitly set to `null` (overrides `config`).
    /// - `Some(Some(n))`: argument explicitly set to `n`.
    pub fn from_args_with_options(
        pagination_type: PaginationType,
        args: &BTreeMap<String, JsonValue>,
        directive_default_count: Option<Option<usize>>,
        directive_max_count: Option<Option<usize>>,
        directive_allow_unlimited: Option<bool>,
        config: &PaginationConfig,
    ) -> Result<Self> {
        let default_count = match directive_default_count {
            Some(explicit) => explicit,
            None => config.default_count.and_then(|v| usize::try_from(v).ok()),
        };
        let max_count = match directive_max_count {
            Some(explicit) => explicit,
            None => config.max_count.and_then(|v| usize::try_from(v).ok()),
        };
        let allow_unlimited = directive_allow_unlimited.unwrap_or(config.allow_unlimited);

        let explicit_null_first = args.get("first").is_some_and(JsonValue::is_null);
        let raw_first = parse_optional_non_negative_int(args.get("first"), "first")?;
        let raw_last = parse_optional_non_negative_int(args.get("last"), "last")?;
        let raw_page = parse_optional_non_negative_int(args.get("page"), "page")?;
        let after = args
            .get("after")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let before = args
            .get("before")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);

        if pagination_type == PaginationType::Connection
            && raw_first.is_some()
            && raw_last.is_some()
        {
            return Err(MeridiasBeaconError::Execution(
                "Cannot specify both `first` and `last` arguments on a Connection.".to_owned(),
            ));
        }

        let is_backward_connection =
            pagination_type == PaginationType::Connection && raw_last.is_some();
        let first = if is_backward_connection || explicit_null_first {
            None
        } else {
            raw_first.or(default_count)
        };

        if !is_backward_connection && first.is_none() {
            if let Some(max) = max_count
                && (allow_unlimited || explicit_null_first)
            {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Maximum count of {max} items requested exceeded (requested unlimited)."
                )));
            }

            if allow_unlimited {
                // All items fit on a single page, so requested page/cursors are irrelevant.
                return Ok(Self {
                    pagination_type,
                    first: None,
                    page: 1,
                    after: None,
                    last: None,
                    before: None,
                    default_count,
                    max_count: None,
                    needs_total: false,
                    cursor_mode: config.cursor_mode,
                    allow_unlimited: true,
                });
            }

            if explicit_null_first {
                return Err(MeridiasBeaconError::Execution(
                    "Unlimited pagination (`first: null`) is not allowed on this field.".to_owned(),
                ));
            }

            if pagination_type != PaginationType::Connection {
                return Err(MeridiasBeaconError::Execution(
                    "Pagination requires a `first` argument or a configured `defaultCount`."
                        .to_owned(),
                ));
            }
        }

        let effective_count = first.or(raw_last);
        if let (Some(count), Some(max)) = (effective_count, max_count)
            && count > max
        {
            return Err(MeridiasBeaconError::Execution(format!(
                "Maximum count of {max} items requested exceeded (requested {count})."
            )));
        }

        let page = raw_page.unwrap_or(1).max(1);

        Ok(Self {
            pagination_type,
            first,
            page,
            after,
            last: raw_last,
            before,
            default_count,
            max_count,
            needs_total: !matches!(pagination_type, PaginationType::Simple),
            cursor_mode: config.cursor_mode,
            allow_unlimited: allow_unlimited && !is_backward_connection,
        })
    }

    /// Returns the requested items-per-page count (`first`, `last`, or `default_count`, or `0`).
    #[must_use]
    pub fn per_page(&self) -> usize {
        self.first
            .or(self.last)
            .or(self.default_count)
            .unwrap_or(10)
    }

    /// Returns `true` when `first: 0` (or `last: 0`) was explicitly requested.
    #[must_use]
    pub fn is_zero_per_page(&self) -> bool {
        self.first == Some(0) || self.last == Some(0)
    }

    /// Returns `true` when unlimited results (`first: null` with `allow_unlimited`) were requested.
    #[must_use]
    pub const fn is_unlimited(&self) -> bool {
        self.allow_unlimited && self.first.is_none() && self.last.is_none()
    }

    /// Computes the exact 0-based offset & limit window, optionally using `total` for
    /// backward Relay (`last`/`before`) cursor calculations.
    pub fn resolve_window(&self, total: Option<usize>) -> Result<PaginationWindow> {
        if self.is_unlimited() {
            return Ok(PaginationWindow {
                offset: 0,
                limit: total.unwrap_or(usize::MAX),
                current_page: 1,
                is_backward: false,
                has_previous_page: false,
            });
        }
        match self.pagination_type {
            PaginationType::Paginator | PaginationType::Simple => {
                let limit = self.first.or(self.default_count).unwrap_or(10);
                let page = self.page.max(1);
                let offset = page.saturating_sub(1).saturating_mul(limit);
                Ok(PaginationWindow {
                    offset,
                    limit,
                    current_page: page,
                    is_backward: false,
                    has_previous_page: page > 1 && offset > 0,
                })
            }
            PaginationType::Connection => {
                let after_offset = match &self.after {
                    Some(c) => Some(Cursor::decode(c)?.saturating_add(1)),
                    None => None,
                };
                let before_offset = match &self.before {
                    Some(c) => Some(Cursor::decode(c)?),
                    None => None,
                };

                if let Some(last) = self.last {
                    let end = before_offset.unwrap_or_else(|| total.unwrap_or(0));
                    let clamped_end = match total {
                        Some(t) => end.min(t),
                        None => end,
                    };
                    let min_start = after_offset.unwrap_or(0);
                    let start = clamped_end.saturating_sub(last).max(min_start);
                    let limit = clamped_end.saturating_sub(start);
                    let current_page = start.checked_div(last).map_or(1, |q| q + 1);
                    return Ok(PaginationWindow {
                        offset: start,
                        limit,
                        current_page,
                        is_backward: true,
                        has_previous_page: start > 0,
                    });
                }

                let start = after_offset.unwrap_or(0);
                let requested = self.first.or(self.default_count).unwrap_or(10);
                let limit = if let Some(before) = before_offset {
                    before.saturating_sub(start).min(requested)
                } else {
                    requested
                };
                let current_page = start.checked_div(requested).map_or(1, |q| q + 1);
                Ok(PaginationWindow {
                    offset: start,
                    limit,
                    current_page,
                    is_backward: false,
                    has_previous_page: start > 0,
                })
            }
        }
    }
}

fn parse_optional_non_negative_int(
    value: Option<&JsonValue>,
    arg_name: &str,
) -> Result<Option<usize>> {
    let Some(val) = value else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    if let Some(i) = val.as_i64() {
        if i < 0 {
            return Err(MeridiasBeaconError::Execution(format!(
                "Pagination argument `{arg_name}` must be non-negative, got {i}."
            )));
        }
        return Ok(Some(usize::try_from(i).unwrap_or(usize::MAX)));
    }
    if let Some(u) = val.as_u64() {
        return Ok(Some(usize::try_from(u).unwrap_or(usize::MAX)));
    }
    Err(MeridiasBeaconError::Execution(format!(
        "Pagination argument `{arg_name}` expects an integer."
    )))
}
