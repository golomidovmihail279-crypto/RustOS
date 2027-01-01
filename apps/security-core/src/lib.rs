#![no_std]

//! Fixed-capacity capability table for RustOS.
//!
//! The table is intended to be owned by trusted kernel code. Applications must
//! never receive a mutable reference to it or be allowed to mint capabilities.

const KNOWN_RIGHTS: u32 = (1 << 13) - 1;

/// A kernel-assigned identity for a file, device, service, process, or IPC object.
/// It is an identifier, not a pointer or a user-controlled memory address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceId(u64);

impl ResourceId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Operations granted by a capability.
///
/// Rights are deliberately generic; the kernel service handling the resource
/// decides what each right means for that resource type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights(u32);

impl Rights {
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);
    pub const DELETE: Self = Self(1 << 3);
    pub const ENUMERATE: Self = Self(1 << 4);
    pub const CONTROL: Self = Self(1 << 5);
    pub const MAP: Self = Self(1 << 6);
    pub const SEND: Self = Self(1 << 7);
    pub const RECEIVE: Self = Self(1 << 8);
    pub const CONNECT: Self = Self(1 << 9);
    pub const LISTEN: Self = Self(1 << 10);
    pub const SPAWN: Self = Self(1 << 11);
    pub const UPDATE: Self = Self(1 << 12);

    /// Builds a rights set while rejecting empty or unknown bits.
    pub const fn from_bits(bits: u32) -> Result<Self, CapabilityError> {
        if bits == 0 || bits & !KNOWN_RIGHTS != 0 {
            return Err(CapabilityError::InvalidRights);
        }
        Ok(Self(bits))
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, requested: Self) -> bool {
        requested.0 != 0 && (self.0 & requested.0) == requested.0
    }

    pub const fn is_valid(self) -> bool {
        self.0 != 0 && (self.0 & !KNOWN_RIGHTS) == 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Opaque slot+generation token. A handle becomes permanently stale when
/// revoked, even if its table slot is later reused for another resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CapabilityHandle {
    slot: u32,
    generation: u32,
}

impl CapabilityHandle {
    pub const fn slot(self) -> u32 {
        self.slot
    }

    pub const fn generation(self) -> u32 {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    resource: ResourceId,
    rights: Rights,
}

#[derive(Clone, Copy)]
struct Slot {
    generation: u32,
    entry: Option<Entry>,
    retired: bool,
}

impl Slot {
    const EMPTY: Self = Self {
        generation: 1,
        entry: None,
        retired: false,
    };

    fn invalidate(&mut self) {
        self.entry = None;
        match self.generation.checked_add(1) {
            Some(next) => self.generation = next,
            None => self.retired = true,
        }
    }
}

/// Errors from capability creation, delegation, access checks, and revocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapabilityError {
    InvalidRights,
    CapacityExceeded,
    SlotIndexOverflow,
    StaleHandle,
    ResourceMismatch,
    PermissionDenied,
    DelegationEscalation,
}

/// A bounded capability table. It never allocates memory dynamically.
///
/// grant is a privileged kernel operation: do not expose it directly to
/// applications. Give applications opaque handles and validate every use
/// through check at the resource-owning service boundary.
pub struct CapabilityTable<const CAPACITY: usize> {
    slots: [Slot; CAPACITY],
    active: usize,
}

impl<const CAPACITY: usize> CapabilityTable<CAPACITY> {
    pub const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; CAPACITY],
            active: 0,
        }
    }

    pub const fn capacity(&self) -> usize {
        CAPACITY
    }

    pub const fn active_count(&self) -> usize {
        self.active
    }

    pub const fn is_empty(&self) -> bool {
        self.active == 0
    }

    /// Creates a new capability. Only trusted kernel services should call this.
    pub fn grant(
        &mut self,
        resource: ResourceId,
        rights: Rights,
    ) -> Result<CapabilityHandle, CapabilityError> {
        validate_rights(rights)?;
        self.insert(Entry { resource, rights })
    }

    /// Creates an independent capability with a strict subset of the parent's
    /// rights. Revoking this handle does not revoke the parent; revoking a
    /// resource with revoke_resource invalidates every handle for that object.
    pub fn delegate(
        &mut self,
        parent: CapabilityHandle,
        delegated_rights: Rights,
    ) -> Result<CapabilityHandle, CapabilityError> {
        validate_rights(delegated_rights)?;
        let parent_entry = self.resolve(parent)?;

        if !parent_entry.rights.contains(delegated_rights) {
            return Err(CapabilityError::DelegationEscalation);
        }

        self.insert(Entry {
            resource: parent_entry.resource,
            rights: delegated_rights,
        })
    }

    /// Checks both object identity and every requested right.
    ///
    /// The caller must pass a kernel-resolved resource ID, never a user pointer.
    pub fn check(
        &self,
        handle: CapabilityHandle,
        resource: ResourceId,
        required: Rights,
    ) -> Result<(), CapabilityError> {
        validate_rights(required)?;
        let entry = self.resolve(handle)?;

        if entry.resource != resource {
            return Err(CapabilityError::ResourceMismatch);
        }
        if !entry.rights.contains(required) {
            return Err(CapabilityError::PermissionDenied);
        }

        Ok(())
    }

    /// Returns the rights held by a live handle after validating its generation.
    pub fn rights(
        &self,
        handle: CapabilityHandle,
    ) -> Result<Rights, CapabilityError> {
        Ok(self.resolve(handle)?.rights)
    }

    /// Revokes exactly one handle and advances its generation.
    pub fn revoke(
        &mut self,
        handle: CapabilityHandle,
    ) -> Result<(), CapabilityError> {
        let slot = self
            .slots
            .get_mut(handle.slot as usize)
            .ok_or(CapabilityError::StaleHandle)?;

        if slot.generation != handle.generation || slot.entry.is_none() {
            return Err(CapabilityError::StaleHandle);
        }

        slot.invalidate();
        self.active -= 1;
        Ok(())
    }

    /// Revokes all handles for a resource, including independently delegated
    /// handles. This is the resource owner's emergency revocation operation.
    pub fn revoke_resource(&mut self, resource: ResourceId) -> usize {
        let mut revoked = 0;

        for slot in &mut self.slots {
            if matches!(slot.entry, Some(entry) if entry.resource == resource) {
                slot.invalidate();
                revoked += 1;
            }
        }

        self.active -= revoked;
        revoked
    }

    fn resolve(
        &self,
        handle: CapabilityHandle,
    ) -> Result<Entry, CapabilityError> {
        let slot = self
            .slots
            .get(handle.slot as usize)
            .ok_or(CapabilityError::StaleHandle)?;

        if slot.generation != handle.generation {
            return Err(CapabilityError::StaleHandle);
        }

        slot.entry.ok_or(CapabilityError::StaleHandle)
    }

    fn insert(
        &mut self,
        entry: Entry,
    ) -> Result<CapabilityHandle, CapabilityError> {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.entry.is_none() && !slot.retired {
                let slot_index =
                    u32::try_from(index).map_err(|_| CapabilityError::SlotIndexOverflow)?;
                let handle = CapabilityHandle {
                    slot: slot_index,
                    generation: slot.generation,
                };

                slot.entry = Some(entry);
                self.active += 1;
                return Ok(handle);
            }
        }

        Err(CapabilityError::CapacityExceeded)
    }
}

impl<const CAPACITY: usize> Default for CapabilityTable<CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_rights(rights: Rights) -> Result<(), CapabilityError> {
    if rights.is_valid() {
        Ok(())
    } else {
        Err(CapabilityError::InvalidRights)
    }
}

#[cfg(test)]
mod tests {
    use super::{CapabilityError, CapabilityTable, ResourceId, Rights};

    const FILE_A: ResourceId = ResourceId::new(10);
    const FILE_B: ResourceId = ResourceId::new(11);

    #[test]
    fn new_table_denies_everything_until_kernel_grants_a_handle() {
        let table = CapabilityTable::<4>::new();
        assert_eq!(table.active_count(), 0);
        assert!(table.is_empty());
    }

    #[test]
    fn grants_only_the_rights_requested_by_the_kernel() {
        let mut table = CapabilityTable::<4>::new();
        let handle = table.grant(FILE_A, Rights::READ).unwrap();

        assert_eq!(table.rights(handle), Ok(Rights::READ));
        assert_eq!(table.check(handle, FILE_A, Rights::READ), Ok(()));
        assert_eq!(
            table.check(handle, FILE_A, Rights::WRITE),
            Err(CapabilityError::PermissionDenied)
        );
    }

    #[test]
    fn resource_identity_is_checked_not_just_the_handle() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.check(handle, FILE_B, Rights::READ),
            Err(CapabilityError::ResourceMismatch)
        );
    }

    #[test]
    fn combined_rights_require_every_bit() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table
            .grant(FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();

        assert_eq!(
            table.check(handle, FILE_A, Rights::READ.union(Rights::WRITE)),
            Ok(())
        );
        assert_eq!(
            table.check(handle, FILE_A, Rights::READ.union(Rights::DELETE)),
            Err(CapabilityError::PermissionDenied)
        );
    }

    #[test]
    fn delegation_can_only_reduce_rights() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table.delegate(parent, Rights::READ).unwrap();

        assert_eq!(table.check(child, FILE_A, Rights::READ), Ok(()));
        assert_eq!(
            table.check(child, FILE_A, Rights::WRITE),
            Err(CapabilityError::PermissionDenied)
        );
        assert_eq!(
            table.delegate(child, Rights::WRITE),
            Err(CapabilityError::DelegationEscalation)
        );
    }

    #[test]
    fn empty_and_unknown_right_sets_are_rejected() {
        assert_eq!(Rights::from_bits(0), Err(CapabilityError::InvalidRights));
        assert_eq!(
            Rights::from_bits(1 << 31),
            Err(CapabilityError::InvalidRights)
        );
        assert_eq!(
            Rights::from_bits(Rights::READ.bits() | Rights::WRITE.bits()),
            Ok(Rights::READ.union(Rights::WRITE))
        );
    }

    #[test]
    fn revoked_handles_are_stale() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(FILE_A, Rights::READ).unwrap();
        table.revoke(handle).unwrap();

        assert_eq!(
            table.check(handle, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(table.active_count(), 0);
    }

    #[test]
    fn reusing_a_slot_does_not_revive_an_old_handle() {
        let mut table = CapabilityTable::<1>::new();
        let old = table.grant(FILE_A, Rights::READ).unwrap();
        table.revoke(old).unwrap();
        let new = table.grant(FILE_B, Rights::WRITE).unwrap();

        assert_eq!(old.slot(), new.slot());
        assert_ne!(old.generation(), new.generation());
        assert_eq!(
            table.check(old, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(table.check(new, FILE_B, Rights::WRITE), Ok(()));
    }

    #[test]
    fn revoking_a_resource_invalidates_every_delegated_handle() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table.delegate(parent, Rights::READ).unwrap();

        assert_eq!(table.revoke_resource(FILE_A), 2);
        assert_eq!(table.active_count(), 0);
        assert_eq!(
            table.check(parent, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(
            table.check(child, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn revoking_one_handle_does_not_revoke_another_handle() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table.delegate(parent, Rights::READ).unwrap();

        table.revoke(child).unwrap();
        assert_eq!(table.check(parent, FILE_A, Rights::WRITE), Ok(()));
        assert_eq!(
            table.check(child, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn full_table_rejects_new_grants_without_overwriting_existing_entries() {
        let mut table = CapabilityTable::<1>::new();
        let handle = table.grant(FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.grant(FILE_B, Rights::WRITE),
            Err(CapabilityError::CapacityExceeded)
        );
        assert_eq!(table.check(handle, FILE_A, Rights::READ), Ok(()));
    }

    #[test]
    fn generation_overflow_retires_the_slot_instead_of_reusing_it() {
        let mut table = CapabilityTable::<1>::new();
        table.slots[0].generation = u32::MAX;
        let handle = table.grant(FILE_A, Rights::READ).unwrap();

        table.revoke(handle).unwrap();
        assert_eq!(
            table.grant(FILE_B, Rights::WRITE),
            Err(CapabilityError::CapacityExceeded)
        );
        assert_eq!(
            table.check(handle, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn revoking_unknown_resource_is_a_no_op() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(FILE_A, Rights::READ).unwrap();

        assert_eq!(table.revoke_resource(FILE_B), 0);
        assert_eq!(table.check(handle, FILE_A, Rights::READ), Ok(()));
    }
}
