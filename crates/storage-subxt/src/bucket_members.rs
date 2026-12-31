// SPDX-License-Identifier: Apache-2.0

//! Paged read of a bucket's members through the `bucket_members` runtime API.

use std::future::Future;
use subxt::utils::AccountId32;

/// Page size [`read_member_pages`] requests from the `bucket_members` runtime
/// API.
pub const BUCKET_MEMBERS_PAGE_LIMIT: u32 = 256;

/// Failure of [`read_member_pages`].
#[derive(Debug, PartialEq, Eq)]
pub enum MemberPagesError<E> {
    /// `read_page` failed.
    Read(E),
    /// A page ended at the cursor it started after.
    RepeatedPage,
}

/// A bucket's members and their roles. Calls `read_page` with the exclusive
/// cursor and [`BUCKET_MEMBERS_PAGE_LIMIT`] until a page has fewer members
/// than the limit.
pub async fn read_member_pages<ReadPage, Page, R, E>(
    read_page: ReadPage,
) -> Result<Vec<(AccountId32, R)>, MemberPagesError<E>>
where
    ReadPage: FnMut(Option<AccountId32>, u32) -> Page,
    Page: Future<Output = Result<Vec<(AccountId32, R)>, E>>,
{
    read_pages_of(BUCKET_MEMBERS_PAGE_LIMIT, read_page).await
}

async fn read_pages_of<ReadPage, Page, R, E>(
    limit: u32,
    mut read_page: ReadPage,
) -> Result<Vec<(AccountId32, R)>, MemberPagesError<E>>
where
    ReadPage: FnMut(Option<AccountId32>, u32) -> Page,
    Page: Future<Output = Result<Vec<(AccountId32, R)>, E>>,
{
    let mut members = Vec::new();
    let mut start_after = None;
    loop {
        let page = read_page(start_after, limit)
            .await
            .map_err(MemberPagesError::Read)?;
        let last = page.last().map(|(account, _)| *account);
        // The cursor is exclusive, so a page that ends at it is a repeat.
        if last.is_some() && last == start_after {
            return Err(MemberPagesError::RepeatedPage);
        }
        let is_last_page = page.len() < limit as usize;
        members.extend(page);
        if is_last_page {
            return Ok(members);
        }
        start_after = last;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs [`read_pages_of`] with `limit` over `stored` members. Returns the
    /// result and the cursor of every request. `ignore_cursor` makes every
    /// request return the first page.
    async fn read_members(
        stored: u8,
        limit: u32,
        ignore_cursor: bool,
    ) -> (
        Result<Vec<(AccountId32, u8)>, MemberPagesError<&'static str>>,
        Vec<Option<u8>>,
    ) {
        let mut cursors = Vec::new();
        let result = read_pages_of(limit, |start_after, limit| {
            let cursor = start_after.map(|account| account.0[0]);
            cursors.push(cursor);
            let first = match cursor {
                Some(last) if !ignore_cursor => last + 1,
                _ => 0,
            };
            let page = (first..stored)
                .take(limit as usize)
                .map(|n| (AccountId32([n; 32]), n))
                .collect();
            std::future::ready(Ok(page))
        })
        .await;
        (result, cursors)
    }

    #[tokio::test]
    async fn stops_at_a_page_below_the_limit() {
        let (members, cursors) = read_members(5, 2, false).await;
        let members = members.unwrap();
        assert_eq!(members.len(), 5);
        assert_eq!(members[4], (AccountId32([4; 32]), 4));
        assert_eq!(cursors, [None, Some(1), Some(3)]);

        // One request when every member is in the first page.
        let (members, cursors) = read_members(1, 2, false).await;
        assert_eq!(members.unwrap().len(), 1);
        assert_eq!(cursors, [None]);
    }

    #[tokio::test]
    async fn reads_an_empty_page_after_a_full_last_page() {
        let (members, cursors) = read_members(4, 2, false).await;
        assert_eq!(members.unwrap().len(), 4);
        assert_eq!(cursors, [None, Some(1), Some(3)]);

        let (members, cursors) = read_members(0, 2, false).await;
        assert!(members.unwrap().is_empty());
        assert_eq!(cursors, [None]);
    }

    #[tokio::test]
    async fn fails_on_a_repeated_page() {
        let (result, cursors) = read_members(5, 2, true).await;
        assert_eq!(result, Err(MemberPagesError::RepeatedPage));
        assert_eq!(cursors, [None, Some(1)]);
    }

    #[tokio::test]
    async fn returns_a_read_error() {
        let result = read_member_pages(|_, limit| {
            assert_eq!(limit, BUCKET_MEMBERS_PAGE_LIMIT);
            std::future::ready(Err::<Vec<(AccountId32, u8)>, _>("chain down"))
        })
        .await;
        assert_eq!(result, Err(MemberPagesError::Read("chain down")));
    }
}
