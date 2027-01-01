//! Platform-independent policy for the Windows private ACL.
//!
//! Trustee deduplication and raw DACL verification do not call Win32 APIs, so
//! they live here to stay testable on every target (including Linux CI where
//! the Windows-only adapter is not compiled). The Windows adapter builds the
//! DACL and supplies its platform flag/mask values.

/// Maximum trusted principals on a private file's DACL: the current user,
/// LocalSystem, and BuiltinAdministrators.
pub(crate) const MAX_TRUSTEES: usize = 3;

// Win32 ACL/ACE layout constants used by the byte-level verifier. The Windows
// adapter sources the matching values from `windows_sys` when it builds and
// copies ACLs; these pin the raw layout checks here.
const ACL_HEADER_SIZE: usize = 8;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const INHERITED_ACE: u8 = 0x10;

/// Returns the indices of the first occurrence of each unique SID in
/// `candidates`, preserving candidate order.
///
/// A process token can yield the same SID as one of the well-known trustees
/// (most notably LocalSystem); selecting unique candidates keeps the built
/// DACL and the verification expectation aligned.
pub(crate) fn unique_candidate_indices(candidates: &[&[u8]]) -> Vec<usize> {
    let mut unique = Vec::new();
    for (index, bytes) in candidates.iter().enumerate() {
        if unique
            .iter()
            .any(|&existing| candidates[existing] == *bytes)
        {
            continue;
        }
        unique.push(index);
    }
    unique
}

fn validate_expected_sids(expected: &[Vec<u8>]) -> Result<(), ()> {
    if expected.is_empty() || expected.len() > MAX_TRUSTEES {
        return Err(());
    }
    for (index, sid) in expected.iter().enumerate() {
        if expected[..index].contains(sid) {
            return Err(());
        }
    }
    Ok(())
}

/// Verifies that `acl` contains exactly the `expected` trustee set: the
/// expected SID list must be non-empty, at most [`MAX_TRUSTEES`] entries, and
/// free of duplicates (the caller deduplicates candidates first, so a
/// duplicate expectation is a bug rather than something to fold away).
pub(crate) fn verify_acl_bytes(
    acl: &[u8],
    expected_flags: u8,
    access_mask: u32,
    expected: &[Vec<u8>],
) -> Result<(), ()> {
    validate_expected_sids(expected)?;
    if acl.len() < ACL_HEADER_SIZE
        || read_u16(acl, 2)? as usize != acl.len()
        || read_u16(acl, 4)? as usize != expected.len()
    {
        return Err(());
    }
    let mut matched = [false; MAX_TRUSTEES];
    let mut offset = ACL_HEADER_SIZE;
    for _ in 0..expected.len() {
        let header_end = offset.checked_add(4).ok_or(())?;
        let header = acl.get(offset..header_end).ok_or(())?;
        let ace_size = u16::from_le_bytes([header[2], header[3]]) as usize;
        let ace_end = offset.checked_add(ace_size).ok_or(())?;
        let ace = acl.get(offset..ace_end).ok_or(())?;
        if header[0] != ACCESS_ALLOWED_ACE_TYPE
            || header[1] & INHERITED_ACE != 0
            || header[1] != expected_flags
            || ace.len() < 16
            || read_u32(ace, 4)? != access_mask
        {
            return Err(());
        }
        let sid = ace.get(8..).ok_or(())?;
        let sub_authorities = *sid.get(1).ok_or(())? as usize;
        if sid.first() != Some(&1)
            || 8_usize
                .checked_add(sub_authorities.checked_mul(4).ok_or(())?)
                .ok_or(())?
                != sid.len()
        {
            return Err(());
        }
        let Some(position) = expected
            .iter()
            .position(|expected_sid| expected_sid.as_slice() == sid)
        else {
            return Err(());
        };
        if matched[position] {
            return Err(());
        }
        matched[position] = true;
        offset = ace_end;
    }
    if offset == acl.len() && matched[..expected.len()].iter().all(|value| *value) {
        Ok(())
    } else {
        Err(())
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ()> {
    let raw: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or(())?
        .try_into()
        .map_err(|_| ())?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ()> {
    let raw: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(())?
        .try_into()
        .map_err(|_| ())?;
    Ok(u32::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_ALL_ACCESS_MASK: u32 = 0x001F_01FF;
    const ACL_REVISION: u8 = 2;

    fn sid(value: u8) -> Vec<u8> {
        // SID: revision 1, one subauthority, 6-byte authority (NT), 4-byte RID.
        vec![1, 1, 0, 0, 0, 0, 0, 5, value, 0, 0, 0]
    }

    fn synthetic_acl(expected_flags: u8, sids: &[&[u8]]) -> Vec<u8> {
        let mut acl = vec![0_u8; ACL_HEADER_SIZE];
        let total = ACL_HEADER_SIZE + sids.iter().map(|sid| 8 + sid.len()).sum::<usize>();
        acl[0] = ACL_REVISION;
        acl[2..4].copy_from_slice(&(total as u16).to_le_bytes());
        acl[4..6].copy_from_slice(&(sids.len() as u16).to_le_bytes());
        for sid in sids {
            let ace_size = (8 + sid.len()) as u16;
            acl.push(ACCESS_ALLOWED_ACE_TYPE);
            acl.push(expected_flags);
            acl.extend_from_slice(&ace_size.to_le_bytes());
            acl.extend_from_slice(&FILE_ALL_ACCESS_MASK.to_le_bytes());
            acl.extend_from_slice(sid);
        }
        acl
    }

    #[test]
    fn unique_candidate_indices_keep_first_occurrence_of_each_sid() {
        let a = sid(1);
        let b = sid(2);
        let c = sid(3);

        let distinct = [a.as_slice(), b.as_slice(), c.as_slice()];
        assert_eq!(unique_candidate_indices(&distinct), vec![0, 1, 2]);

        let duplicate_first = [a.as_slice(), a.as_slice(), b.as_slice()];
        assert_eq!(unique_candidate_indices(&duplicate_first), vec![0, 2]);

        let duplicate_last = [a.as_slice(), b.as_slice(), b.as_slice()];
        assert_eq!(unique_candidate_indices(&duplicate_last), vec![0, 1]);

        let all_same = [a.as_slice(), a.as_slice(), a.as_slice()];
        assert_eq!(unique_candidate_indices(&all_same), vec![0]);

        let single = [a.as_slice()];
        assert_eq!(unique_candidate_indices(&single), vec![0]);
    }

    #[test]
    fn verify_accepts_one_two_and_three_unique_aces() {
        let a = sid(1);
        let b = sid(2);
        let c = sid(3);
        for flags in [0_u8, 0x3] {
            let expected_one = vec![a.clone()];
            let acl_one = synthetic_acl(flags, &[a.as_slice()]);
            assert_eq!(
                verify_acl_bytes(&acl_one, flags, FILE_ALL_ACCESS_MASK, &expected_one),
                Ok(())
            );

            let expected_two = vec![a.clone(), b.clone()];
            let acl_two = synthetic_acl(flags, &[a.as_slice(), b.as_slice()]);
            assert_eq!(
                verify_acl_bytes(&acl_two, flags, FILE_ALL_ACCESS_MASK, &expected_two),
                Ok(())
            );

            let expected_three = vec![a.clone(), b.clone(), c.clone()];
            let acl_three = synthetic_acl(flags, &[a.as_slice(), b.as_slice(), c.as_slice()]);
            assert_eq!(
                verify_acl_bytes(&acl_three, flags, FILE_ALL_ACCESS_MASK, &expected_three),
                Ok(())
            );
        }
    }

    #[test]
    fn validate_expected_sids_rejects_duplicates_and_invalid_counts() {
        let a = sid(1);
        let b = sid(2);
        let c = sid(3);
        let d = sid(4);
        assert!(validate_expected_sids(&[]).is_err());
        assert!(validate_expected_sids(std::slice::from_ref(&a)).is_ok());
        assert!(validate_expected_sids(&[a.clone(), b.clone(), c.clone()]).is_ok());
        assert!(validate_expected_sids(&[a.clone(), a.clone()]).is_err());
        assert!(validate_expected_sids(&[a.clone(), b.clone(), a.clone()]).is_err());
        assert!(validate_expected_sids(&[a, b, c, d]).is_err());
    }

    #[test]
    fn verify_rejects_duplicate_expected_sids() {
        let a = sid(1);
        let b = sid(2);
        let expected = vec![a.clone(), a.clone()];
        // Even an ACL with the same duplicate ACEs is refused up front: the
        // expected set must itself be unique.
        let duplicate_acl = synthetic_acl(0, &[a.as_slice(), a.as_slice()]);
        assert!(verify_acl_bytes(&duplicate_acl, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());
        let single_acl = synthetic_acl(0, &[a.as_slice()]);
        assert!(verify_acl_bytes(&single_acl, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());

        let expected_unique = vec![a.clone(), b.clone()];
        let acl_unique = synthetic_acl(0, &[a.as_slice(), b.as_slice()]);
        assert_eq!(
            verify_acl_bytes(&acl_unique, 0, FILE_ALL_ACCESS_MASK, &expected_unique),
            Ok(())
        );
    }

    #[test]
    fn verify_rejects_duplicate_missing_and_extra_aces() {
        let a = sid(1);
        let b = sid(2);
        let expected = vec![a.clone(), b.clone()];

        // Same ACE count as expected, but the second ACE repeats the first
        // SID, exercising the matched-position duplicate guard.
        let duplicate_ace = synthetic_acl(0, &[a.as_slice(), a.as_slice()]);
        assert!(verify_acl_bytes(&duplicate_ace, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());

        let extra_ace = synthetic_acl(0, &[a.as_slice(), a.as_slice(), b.as_slice()]);
        assert!(verify_acl_bytes(&extra_ace, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());

        let missing_ace = synthetic_acl(0, &[a.as_slice()]);
        assert!(verify_acl_bytes(&missing_ace, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());

        let wrong_sid = sid(9);
        let wrong_ace = synthetic_acl(0, &[a.as_slice(), wrong_sid.as_slice()]);
        assert!(verify_acl_bytes(&wrong_ace, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());
    }

    #[test]
    fn truncated_ace_is_rejected_without_reading_past_the_acl() {
        let mut acl = vec![0_u8; 12];
        let acl_len = acl.len() as u16;
        acl[2..4].copy_from_slice(&acl_len.to_le_bytes());
        acl[4..6].copy_from_slice(&3_u16.to_le_bytes());
        acl[8] = 0;
        acl[10..12].copy_from_slice(&u16::MAX.to_le_bytes());

        let expected = vec![sid(1), sid(2), sid(3)];
        assert!(verify_acl_bytes(&acl, 0, FILE_ALL_ACCESS_MASK, &expected).is_err());
    }
}
