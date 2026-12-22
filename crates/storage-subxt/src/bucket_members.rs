// SPDX-License-Identifier: Apache-2.0

//! Paged read of a bucket's members through the `bucket_members` runtime API.

use std::future::Future;
use subxt::utils::AccountId32;

/// Page size to request from the `bucket_members` runtime API. The runtime
/// can return fewer.
pub const BUCKET_MEMBERS_PAGE_LIMIT: u32 = 256;

/// Failure of [`read_member_pages`].
#[derive(Debug, PartialEq, Eq)]
pub enum MemberPagesError<E> {
    /// `read_page` failed.
    Read(E),
    /// A page ended at the cursor it started after.
    RepeatedPage,
}

/// Members of `bucket_id` and their roles. Reads pages with `read_page`, which
/// takes the exclusive cursor, until an empty page or until `member_count`
/// members are read. `member_count` must be `Bucket::member_count` at the
/// block of the pages; a different number of members read logs a warning.
pub async fn read_member_pages<ReadPage, Page, R, E>(
    bucket_id: storage_primitives::BucketId,
    member_count: u32,
    mut read_page: ReadPage,
) -> Result<Vec<(AccountId32, R)>, MemberPagesError<E>>
where
    ReadPage: FnMut(Option<AccountId32>) -> Page,
    Page: Future<Output = Result<Vec<(AccountId32, R)>, E>>,
{
    let mut members = Vec::new();
    let mut start_after = None;
    loop {
        let page = read_page(start_after)
            .await
            .map_err(MemberPagesError::Read)?;
        let Some(last) = page.last().map(|(account, _)| *account) else {
            if members.len() != member_count as usize {
                tracing::warn!(
                    bucket_id,
                    member_count,
                    read = members.len(),
                    "bucket_members returned a different number of members than member_count"
                );
            }
            return Ok(members);
        };
        // The cursor is exclusive, so a page that ends at it is a repeat.
        if Some(last) == start_after {
            return Err(MemberPagesError::RepeatedPage);
        }
        members.extend(page);
        if members.len() == member_count as usize {
            return Ok(members);
        }
        start_after = Some(last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs [`read_member_pages`] over `stored` members in pages of at most
    /// `page_size`. Returns the result and the cursor of every request.
    /// `ignore_cursor` makes every request return the first page.
    async fn read_members(
        stored: u8,
        page_size: usize,
        member_count: u32,
        ignore_cursor: bool,
    ) -> (
        Result<Vec<(AccountId32, u8)>, MemberPagesError<&'static str>>,
        Vec<Option<u8>>,
    ) {
        let mut cursors = Vec::new();
        let result = read_member_pages(1, member_count, |start_after| {
            let cursor = start_after.map(|account| account.0[0]);
            cursors.push(cursor);
            let first = match cursor {
                Some(last) if !ignore_cursor => last + 1,
                _ => 0,
            };
            let page = (first..stored)
                .take(page_size)
                .map(|n| (AccountId32([n; 32]), n))
                .collect();
            std::future::ready(Ok(page))
        })
        .await;
        (result, cursors)
    }

    #[tokio::test]
    async fn stops_when_member_count_members_are_read() {
        let (members, cursors) = read_members(5, 2, 5, false).await;
        let members = members.unwrap();
        assert_eq!(members.len(), 5);
        assert_eq!(members[4], (AccountId32([4; 32]), 4));
        // No request for an empty page after the fifth member.
        assert_eq!(cursors, [None, Some(1), Some(3)]);
    }

    #[tokio::test]
    async fn reads_to_an_empty_page_when_member_count_differs() {
        // More members than `member_count`.
        let (members, cursors) = read_members(5, 2, 3, false).await;
        assert_eq!(members.unwrap().len(), 5);
        assert_eq!(cursors, [None, Some(1), Some(3), Some(4)]);

        // Fewer members than `member_count`.
        let (members, cursors) = read_members(2, 2, 9, false).await;
        assert_eq!(members.unwrap().len(), 2);
        assert_eq!(cursors, [None, Some(1)]);
    }

    #[tokio::test]
    async fn fails_on_a_repeated_page() {
        let (result, cursors) = read_members(5, 2, 5, true).await;
        assert_eq!(result, Err(MemberPagesError::RepeatedPage));
        assert_eq!(cursors, [None, Some(1)]);
    }

    #[tokio::test]
    async fn returns_a_read_error() {
        let result = read_member_pages(1, 5, |_| {
            std::future::ready(Err::<Vec<(AccountId32, u8)>, _>("chain down"))
        })
        .await;
        assert_eq!(result, Err(MemberPagesError::Read("chain down")));
    }
}
