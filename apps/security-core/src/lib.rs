#![no_std]

//! Fixed-capacity capability table for RustOS.
//!
//! The table is intended to be owned by trusted kernel code. Applications must
//! never receive a mutable reference to it or be allowed to mint capabilities.

const KNOWN_RIGHTS: u32 = (1 << 13) - 1;

/// Kernel-assigned identity of a process or other security principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrincipalId(u64);

impl PrincipalId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Kernel-assigned identity for a file, device, service, process, or IPC object.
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
    owner: PrincipalId,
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
    PrincipalMismatch,
    ResourceMismatch,
    PermissionDenied,
    DelegationEscalation,
}

/// A bounded capability table. It never allocates memory dynamically.
///
/// grant, revoke, revoke_subject, and revoke_resource are privileged kernel
/// operations. Applications receive opaque handles only. Every resource
/// operation must pass the caller's PrincipalId to check at the service boundary.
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

    /// Creates a capability for one specific principal.
    /// Only trusted kernel services should call this method.
    pub fn grant(
        &mut self,
        owner: PrincipalId,
        resource: ResourceId,
        rights: Rights,
    ) -> Result<CapabilityHandle, CapabilityError> {
        validate_rights(rights)?;
        self.insert(Entry {
            owner,
            resource,
            rights,
        })
    }

    /// Delegates a strict subset of the caller's rights to another principal.
    /// The new handle is bound to the recipient and cannot be used by the sender.
    pub fn delegate(
        &mut self,
        parent: CapabilityHandle,
        from: PrincipalId,
        to: PrincipalId,
        delegated_rights: Rights,
    ) -> Result<CapabilityHandle, CapabilityError> {
        validate_rights(delegated_rights)?;
        let parent_entry = self.resolve(parent, from)?;

        if !parent_entry.rights.contains(delegated_rights) {
            return Err(CapabilityError::DelegationEscalation);
        }

        self.insert(Entry {
            owner: to,
            resource: parent_entry.resource,
            rights: delegated_rights,
        })
    }

    /// Checks principal ownership, object identity, and every requested right.
    ///
    /// The caller must pass a kernel-resolved resource ID, never a user pointer.
    pub fn check(
        &self,
        handle: CapabilityHandle,
        caller: PrincipalId,
        resource: ResourceId,
        required: Rights,
    ) -> Result<(), CapabilityError> {
        validate_rights(required)?;
        let entry = self.resolve(handle, caller)?;

        if entry.resource != resource {
            return Err(CapabilityError::ResourceMismatch);
        }
        if !entry.rights.contains(required) {
            return Err(CapabilityError::PermissionDenied);
        }

        Ok(())
    }

    /// Returns rights only to the principal that owns this live handle.
    pub fn rights(
        &self,
        handle: CapabilityHandle,
        caller: PrincipalId,
    ) -> Result<Rights, CapabilityError> {
        Ok(self.resolve(handle, caller)?.rights)
    }

    /// Revokes exactly one handle and advances its generation.
    /// This is a privileged kernel operation.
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

    /// Revokes every capability owned by an exiting or terminated principal.
    pub fn revoke_subject(&mut self, owner: PrincipalId) -> usize {
        let mut revoked = 0;

        for slot in &mut self.slots {
            if matches!(slot.entry, Some(entry) if entry.owner == owner) {
                slot.invalidate();
                revoked += 1;
            }
        }

        self.active -= revoked;
        revoked
    }

    /// Revokes all handles for a resource, including delegated handles owned
    /// by other principals. Use this when the resource is removed or compromised.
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
        caller: PrincipalId,
    ) -> Result<Entry, CapabilityError> {
        let slot = self
            .slots
            .get(handle.slot as usize)
            .ok_or(CapabilityError::StaleHandle)?;

        if slot.generation != handle.generation {
            return Err(CapabilityError::StaleHandle);
        }

        let entry = slot.entry.ok_or(CapabilityError::StaleHandle)?;
        if entry.owner != caller {
            return Err(CapabilityError::PrincipalMismatch);
        }

        Ok(entry)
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
    use super::{CapabilityError, CapabilityTable, PrincipalId, ResourceId, Rights};

    const PROCESS_A: PrincipalId = PrincipalId::new(1);
    const PROCESS_B: PrincipalId = PrincipalId::new(2);
    const PROCESS_C: PrincipalId = PrincipalId::new(3);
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
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(table.rights(handle, PROCESS_A), Ok(Rights::READ));
        assert_eq!(table.check(handle, PROCESS_A, FILE_A, Rights::READ), Ok(()));
        assert_eq!(
            table.check(handle, PROCESS_A, FILE_A, Rights::WRITE),
            Err(CapabilityError::PermissionDenied)
        );
    }

    #[test]
    fn capability_handles_are_bound_to_their_owner() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.check(handle, PROCESS_B, FILE_A, Rights::READ),
            Err(CapabilityError::PrincipalMismatch)
        );
        assert_eq!(
            table.rights(handle, PROCESS_B),
            Err(CapabilityError::PrincipalMismatch)
        );
    }

    #[test]
    fn resource_identity_is_checked_not_just_the_handle() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.check(handle, PROCESS_A, FILE_B, Rights::READ),
            Err(CapabilityError::ResourceMismatch)
        );
    }

    #[test]
    fn combined_rights_require_every_bit() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table
            .grant(PROCESS_A, FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();

        assert_eq!(
            table.check(
                handle,
                PROCESS_A,
                FILE_A,
                Rights::READ.union(Rights::WRITE)
            ),
            Ok(())
        );
        assert_eq!(
            table.check(
                handle,
                PROCESS_A,
                FILE_A,
                Rights::READ.union(Rights::DELETE)
            ),
            Err(CapabilityError::PermissionDenied)
        );
    }

    #[test]
    fn delegation_reduces_rights_and_changes_the_owner() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(PROCESS_A, FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table
            .delegate(parent, PROCESS_A, PROCESS_B, Rights::READ)
            .unwrap();

        assert_eq!(table.check(child, PROCESS_B, FILE_A, Rights::READ), Ok(()));
        assert_eq!(
            table.check(child, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::PrincipalMismatch)
        );
        assert_eq!(
            table.check(child, PROCESS_B, FILE_A, Rights::WRITE),
            Err(CapabilityError::PermissionDenied)
        );
    }

    #[test]
    fn delegation_cannot_escalate_or_start_from_another_owner() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.delegate(parent, PROCESS_A, PROCESS_B, Rights::WRITE),
            Err(CapabilityError::DelegationEscalation)
        );
        assert_eq!(
            table.delegate(parent, PROCESS_B, PROCESS_C, Rights::READ),
            Err(CapabilityError::PrincipalMismatch)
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
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();
        table.revoke(handle).unwrap();

        assert_eq!(
            table.check(handle, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(table.active_count(), 0);
    }

    #[test]
    fn reusing_a_slot_does_not_revive_an_old_handle() {
        let mut table = CapabilityTable::<1>::new();
        let old = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();
        table.revoke(old).unwrap();
        let new = table.grant(PROCESS_B, FILE_B, Rights::WRITE).unwrap();

        assert_eq!(old.slot(), new.slot());
        assert_ne!(old.generation(), new.generation());
        assert_eq!(
            table.check(old, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(table.check(new, PROCESS_B, FILE_B, Rights::WRITE), Ok(()));
    }

    #[test]
    fn exiting_a_process_revokes_all_its_capabilities() {
        let mut table = CapabilityTable::<5>::new();
        let a_file = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();
        let a_device = table.grant(PROCESS_A, FILE_B, Rights::CONTROL).unwrap();
        let b_file = table.grant(PROCESS_B, FILE_A, Rights::READ).unwrap();

        assert_eq!(table.revoke_subject(PROCESS_A), 2);
        assert_eq!(table.active_count(), 1);
        assert_eq!(
            table.check(a_file, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(
            table.check(a_device, PROCESS_A, FILE_B, Rights::CONTROL),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(table.check(b_file, PROCESS_B, FILE_A, Rights::READ), Ok(()));
    }

    #[test]
    fn resource_revocation_invalidates_handles_for_every_owner() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(PROCESS_A, FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table
            .delegate(parent, PROCESS_A, PROCESS_B, Rights::READ)
            .unwrap();

        assert_eq!(table.revoke_resource(FILE_A), 2);
        assert_eq!(table.active_count(), 0);
        assert_eq!(
            table.check(parent, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
        assert_eq!(
            table.check(child, PROCESS_B, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn revoking_one_handle_does_not_revoke_another_handle() {
        let mut table = CapabilityTable::<4>::new();
        let parent = table
            .grant(PROCESS_A, FILE_A, Rights::READ.union(Rights::WRITE))
            .unwrap();
        let child = table
            .delegate(parent, PROCESS_A, PROCESS_B, Rights::READ)
            .unwrap();

        table.revoke(child).unwrap();
        assert_eq!(table.check(parent, PROCESS_A, FILE_A, Rights::WRITE), Ok(()));
        assert_eq!(
            table.check(child, PROCESS_B, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn full_table_rejects_new_grants_without_overwriting_existing_entries() {
        let mut table = CapabilityTable::<1>::new();
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(
            table.grant(PROCESS_B, FILE_B, Rights::WRITE),
            Err(CapabilityError::CapacityExceeded)
        );
        assert_eq!(table.check(handle, PROCESS_A, FILE_A, Rights::READ), Ok(()));
    }

    #[test]
    fn generation_overflow_retires_the_slot_instead_of_reusing_it() {
        let mut table = CapabilityTable::<1>::new();
        table.slots[0].generation = u32::MAX;
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        table.revoke(handle).unwrap();
        assert_eq!(
            table.grant(PROCESS_B, FILE_B, Rights::WRITE),
            Err(CapabilityError::CapacityExceeded)
        );
        assert_eq!(
            table.check(handle, PROCESS_A, FILE_A, Rights::READ),
            Err(CapabilityError::StaleHandle)
        );
    }

    #[test]
    fn revoking_unknown_subject_or_resource_is_a_no_op() {
        let mut table = CapabilityTable::<2>::new();
        let handle = table.grant(PROCESS_A, FILE_A, Rights::READ).unwrap();

        assert_eq!(table.revoke_subject(PROCESS_C), 0);
        assert_eq!(table.revoke_resource(FILE_B), 0);
        assert_eq!(table.check(handle, PROCESS_A, FILE_A, Rights::READ), Ok(()));
    }
}
