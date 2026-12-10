// vhost device i2c
//
// Copyright 2021 Linaro Ltd. All Rights Reserved.
//          Viresh Kumar <viresh.kumar@linaro.org>
//
// SPDX-License-Identifier: Apache-2.0 or BSD-3-Clause

use std::{
    convert,
    io::{self, Result as IoResult},
    mem::size_of,
    sync::Arc,
};

use log::warn;
use thiserror::Error as ThisError;
use vhost::vhost_user::message::{VhostUserProtocolFeatures, VhostUserVirtioFeatures};
use vhost_user_backend::{VhostUserBackendMut, VringRwLock, VringT};
use virtio_bindings::bindings::{
    virtio_config::{VIRTIO_F_NOTIFY_ON_EMPTY, VIRTIO_F_VERSION_1},
    virtio_ring::{VIRTIO_RING_F_EVENT_IDX, VIRTIO_RING_F_INDIRECT_DESC},
};
use virtio_queue::{DescriptorChain, QueueOwnedT};
use vm_memory::{
    ByteValued, Bytes, GuestAddressSpace, GuestMemoryAtomic, GuestMemoryLoadGuard, GuestMemoryMmap,
    Le16, Le32,
};
use vmm_sys_util::{
    epoll::EventSet,
    event::{new_event_consumer_and_notifier, EventConsumer, EventFlag, EventNotifier},
};

use crate::i2c::*;

/// Virtio I2C Feature bits
const VIRTIO_I2C_F_ZERO_LENGTH_REQUEST: u16 = 0;

const QUEUE_SIZE: usize = 1024;
const NUM_QUEUES: usize = 1;

type Result<T> = std::result::Result<T, Error>;

#[derive(Copy, Clone, Debug, Eq, PartialEq, ThisError)]
/// Errors related to vhost-device-i2c daemon.
pub enum Error {
    #[error("Failed to handle event, didn't match EPOLLIN")]
    HandleEventNotEpollIn,
    #[error("Failed to handle unknown event")]
    HandleEventUnknown,
    #[error("Received unexpected write only descriptor at index {0}")]
    UnexpectedWriteOnlyDescriptor(usize),
    #[error("Received unexpected readable descriptor at index {0}")]
    UnexpectedReadableDescriptor(usize),
    #[error("Invalid descriptor count {0}")]
    UnexpectedDescriptorCount(usize),
    #[error("Invalid descriptor size, expected: {0}, found: {1}")]
    UnexpectedDescriptorSize(usize, u32),
    #[error("Buffer of {0} bytes, longer than an I2C message can be")]
    BufferTooLong(u32),
    #[error("Descriptor not found")]
    DescriptorNotFound,
    #[error("Descriptor read failed")]
    DescriptorReadFailed,
    #[error("Descriptor write failed")]
    DescriptorWriteFailed,
    #[error("Failed to send notification")]
    NotificationFailed,
    #[error("Failed to create new EventFd")]
    EventFdFailed,
}

impl convert::From<Error> for io::Error {
    fn from(e: Error) -> Self {
        io::Error::other(e)
    }
}

// I2C definitions from Virtio Spec

/// The final status written by the device
const VIRTIO_I2C_MSG_OK: u8 = 0;
const VIRTIO_I2C_MSG_ERR: u8 = 1;

#[derive(Copy, Clone, Default)]
#[repr(C)]
struct VirtioI2cOutHdr {
    addr: Le16,
    padding: Le16,
    flags: Le32,
}
// SAFETY: The layout of the structure is fixed and can be initialized by
// reading its content from byte array.
unsafe impl ByteValued for VirtioI2cOutHdr {}

/// VirtioI2cOutHdr Flags
const VIRTIO_I2C_FLAGS_FAIL_NEXT: u32 = 1 << 0;
const VIRTIO_I2C_FLAGS_M_RD: u32 = 1 << 1;

#[derive(Copy, Clone, Default)]
#[repr(C)]
struct VirtioI2cInHdr {
    status: u8,
}
// SAFETY: The layout of the structure is fixed and can be initialized by
// reading its content from byte array.
unsafe impl ByteValued for VirtioI2cInHdr {}

pub struct VhostUserI2cBackend<B: I2cBus> {
    bus: Arc<B>,
    event_idx: bool,
    exit_consumer: EventConsumer,
    exit_notifier: EventNotifier,
    mem: Option<GuestMemoryLoadGuard<GuestMemoryMmap>>,
}

type I2cDescriptorChain = DescriptorChain<GuestMemoryLoadGuard<GuestMemoryMmap<()>>>;

/// Returns a chain that could not be served: VIRTIO_I2C_MSG_ERR goes into its
/// last descriptor if that is a writable one with room for it, and the chain
/// goes back to the guest either way, so that the queue goes on.
fn return_bad_chain(vring: &VringRwLock, desc_chain: &I2cDescriptorChain) {
    let mut len = 0;
    if let Some(last) = desc_chain.clone().last() {
        if last.is_write_only()
            && last.len() >= 1
            && desc_chain
                .memory()
                .write_obj(VIRTIO_I2C_MSG_ERR, last.addr())
                .is_ok()
        {
            len = 1;
        }
    }

    if vring.add_used(desc_chain.head_index(), len).is_err() {
        warn!("Couldn't return used descriptors to the ring");
    }
}

impl<B: I2cBus> VhostUserI2cBackend<B> {
    pub fn new(bus: Arc<B>) -> Result<Self> {
        let (exit_consumer, exit_notifier) = new_event_consumer_and_notifier(EventFlag::NONBLOCK)
            .map_err(|_| Error::EventFdFailed)?;
        Ok(VhostUserI2cBackend {
            bus,
            event_idx: false,
            exit_consumer,
            exit_notifier,
            mem: None,
        })
    }

    /// Process the requests in the vring and dispatch replies
    /// Reads the request of a chain, and whether it has
    /// VIRTIO_I2C_FLAGS_FAIL_NEXT.
    fn parse_request(desc_chain: &I2cDescriptorChain) -> Result<(I2cReq, bool)> {
        let descriptors: Vec<_> = desc_chain.clone().collect();

        if (descriptors.len() != 2) && (descriptors.len() != 3) {
            return Err(Error::UnexpectedDescriptorCount(descriptors.len()));
        }

        let desc_out_hdr = descriptors[0];

        if desc_out_hdr.is_write_only() {
            return Err(Error::UnexpectedWriteOnlyDescriptor(0));
        }

        if desc_out_hdr.len() as usize != size_of::<VirtioI2cOutHdr>() {
            return Err(Error::UnexpectedDescriptorSize(
                size_of::<VirtioI2cOutHdr>(),
                desc_out_hdr.len(),
            ));
        }

        let out_hdr = desc_chain
            .memory()
            .read_obj::<VirtioI2cOutHdr>(desc_out_hdr.addr())
            .map_err(|_| Error::DescriptorReadFailed)?;

        let flags = match out_hdr.flags.to_native() & VIRTIO_I2C_FLAGS_M_RD {
            VIRTIO_I2C_FLAGS_M_RD => I2C_M_RD,
            _ => 0,
        };

        let desc_in_hdr = descriptors[descriptors.len() - 1];
        if !desc_in_hdr.is_write_only() {
            return Err(Error::UnexpectedReadableDescriptor(descriptors.len() - 1));
        }

        if desc_in_hdr.len() as usize != size_of::<u8>() {
            return Err(Error::UnexpectedDescriptorSize(
                size_of::<u8>(),
                desc_in_hdr.len(),
            ));
        }

        let (buf, len) = match descriptors.len() {
            // Buffer is available
            3 => {
                let desc_buf = descriptors[1];

                if desc_buf.len() == 0 {
                    return Err(Error::UnexpectedDescriptorSize(1, 0));
                }
                // The guest chooses the length; a message's length is 16
                // bits in virtio-i2c and in Linux's struct i2c_msg.
                let len = u16::try_from(desc_buf.len())
                    .map_err(|_| Error::BufferTooLong(desc_buf.len()))?;
                let mut buf = vec![0; usize::from(len)];

                if flags != I2C_M_RD {
                    if desc_buf.is_write_only() {
                        return Err(Error::UnexpectedWriteOnlyDescriptor(1));
                    }

                    desc_chain
                        .memory()
                        .read(&mut buf, desc_buf.addr())
                        .map_err(|_| Error::DescriptorReadFailed)?;
                } else if !desc_buf.is_write_only() {
                    return Err(Error::UnexpectedReadableDescriptor(1));
                }

                (buf, len)
            }

            _ => (Vec::<u8>::new(), 0),
        };

        Ok((
            I2cReq {
                addr: out_hdr.addr.to_native() >> 1,
                flags,
                len,
                buf,
            },
            out_hdr.flags.to_native() & VIRTIO_I2C_FLAGS_FAIL_NEXT != 0,
        ))
    }

    /// Process the requests in the queue. A chain that cannot be served is
    /// returned with an error, and so are the others of its group; the other
    /// groups are served.
    fn process_requests(
        &self,
        requests: Vec<I2cDescriptorChain>,
        vring: &VringRwLock,
    ) -> Result<bool> {
        if requests.is_empty() {
            return Ok(true);
        }

        let mut reqs: Vec<Option<I2cReq>> = Vec::with_capacity(requests.len());
        let mut fail_next: Vec<bool> = Vec::with_capacity(requests.len());
        for desc_chain in &requests {
            match Self::parse_request(desc_chain) {
                Ok((req, next)) => {
                    reqs.push(Some(req));
                    fail_next.push(next);
                }
                Err(e) => {
                    warn!("Refusing a descriptor chain: {e}");
                    reqs.push(None);
                    fail_next.push(false);
                }
            }
        }

        // One transfer per group: a group ends at the first request without
        // VIRTIO_I2C_FLAGS_FAIL_NEXT. A group still open at the end is
        // transferred as it is: Linux's driver kicks with a partial group
        // when the queue cannot take all of a transfer's requests, and waits
        // for them.
        // A chain that cannot be served ends its group, and fails it: the
        // group is one transfer.
        let mut statuses = vec![VIRTIO_I2C_MSG_ERR; reqs.len()];
        let mut start = 0;
        for (end, &next) in fail_next.iter().enumerate() {
            if next && end + 1 < reqs.len() {
                continue;
            }
            let group = start..=end;
            start = end + 1;
            if reqs[group.clone()].iter().any(Option::is_none) {
                continue;
            }

            let mut transfer: Vec<I2cReq> = reqs[group.clone()]
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            let status = match self.bus.transfer(&mut transfer) {
                Ok(()) => VIRTIO_I2C_MSG_OK,
                Err(_) => VIRTIO_I2C_MSG_ERR,
            };
            statuses[group.clone()].fill(status);
            for (slot, req) in reqs[group].iter_mut().zip(transfer) {
                *slot = Some(req);
            }
        }

        for (i, desc_chain) in requests.iter().enumerate() {
            let Some(req) = &reqs[i] else {
                return_bad_chain(vring, desc_chain);
                continue;
            };
            let in_hdr = VirtioI2cInHdr {
                status: statuses[i],
            };
            let descriptors: Vec<_> = desc_chain.clone().collect();
            let desc_in_hdr = descriptors[descriptors.len() - 1];
            let mut len = size_of::<VirtioI2cInHdr>() as u32;

            if descriptors.len() == 3 {
                let desc_buf = descriptors[1];

                // Write the data read from the I2C device. The direction and
                // length come from the descriptor, not from what the bus left
                // in the request.
                if desc_buf.is_write_only() {
                    let buf = &req.buf;
                    let len = buf.len().min(desc_buf.len() as usize);
                    if desc_chain
                        .memory()
                        .write(&buf[..len], desc_buf.addr())
                        .is_err()
                    {
                        warn!("{}", Error::DescriptorWriteFailed);
                    }
                }

                // Only a read writes into the buffer. Its direction comes
                // from the descriptor too.
                if in_hdr.status == VIRTIO_I2C_MSG_OK && desc_buf.is_write_only() {
                    len += desc_buf.len();
                }
            }

            // Write the transfer status. Without it the guest learns
            // nothing, and the chain goes back with nothing written.
            if desc_chain
                .memory()
                .write_obj::<VirtioI2cInHdr>(in_hdr, desc_in_hdr.addr())
                .is_err()
            {
                warn!("{}", Error::DescriptorWriteFailed);
                len = 0;
            }

            if vring.add_used(desc_chain.head_index(), len).is_err() {
                warn!("Couldn't return used descriptors to the ring");
            }
        }

        Ok(true)
    }

    /// Process the requests in the vring and dispatch replies
    fn process_queue(&self, vring: &VringRwLock) -> Result<()> {
        let requests: Vec<_> = match vring
            .get_mut()
            .get_queue_mut()
            .iter(self.mem.as_ref().unwrap().clone())
        {
            Ok(iter) => iter.collect(),
            // The guest's available ring is broken: wait for the next kick.
            Err(e) => {
                warn!("{}: {e}", Error::DescriptorNotFound);
                return Ok(());
            }
        };

        if self.process_requests(requests, vring)? {
            // Send notification once all the requests are processed
            vring
                .signal_used_queue()
                .map_err(|_| Error::NotificationFailed)?;
        }

        Ok(())
    }
}

/// VhostUserBackendMut trait methods
impl<B: I2cBus> VhostUserBackendMut for VhostUserI2cBackend<B> {
    type Vring = VringRwLock;
    type Bitmap = ();

    fn num_queues(&self) -> usize {
        NUM_QUEUES
    }

    fn max_queue_size(&self) -> usize {
        QUEUE_SIZE
    }

    fn features(&self) -> u64 {
        // this matches the current libvhost defaults except VHOST_F_LOG_ALL
        (1 << VIRTIO_F_VERSION_1)
            | (1 << VIRTIO_F_NOTIFY_ON_EMPTY)
            | (1 << VIRTIO_RING_F_INDIRECT_DESC)
            | (1 << VIRTIO_RING_F_EVENT_IDX)
            | (1 << VIRTIO_I2C_F_ZERO_LENGTH_REQUEST)
            | VhostUserVirtioFeatures::PROTOCOL_FEATURES.bits()
    }

    fn protocol_features(&self) -> VhostUserProtocolFeatures {
        VhostUserProtocolFeatures::MQ
    }

    fn set_event_idx(&mut self, enabled: bool) {
        self.event_idx = enabled;
    }

    fn update_memory(&mut self, mem: GuestMemoryAtomic<GuestMemoryMmap>) -> IoResult<()> {
        self.mem = Some(mem.memory());
        Ok(())
    }

    fn handle_event(
        &mut self,
        device_event: u16,
        evset: EventSet,
        vrings: &[VringRwLock],
        _thread_id: usize,
    ) -> IoResult<()> {
        if evset != EventSet::IN {
            return Err(Error::HandleEventNotEpollIn.into());
        }

        match device_event {
            0 => {
                let vring = &vrings[0];

                if self.event_idx {
                    // vm-virtio's Queue implementation only checks avail_index
                    // once, so to properly support EVENT_IDX we need to keep
                    // calling process_queue() until it stops finding new
                    // requests on the queue.
                    loop {
                        vring.disable_notification().unwrap();
                        self.process_queue(vring)?;
                        if !vring.enable_notification().unwrap() {
                            break;
                        }
                    }
                } else {
                    // Without EVENT_IDX, a single call is enough.
                    self.process_queue(vring)?;
                }
            }

            _ => {
                warn!("unhandled device_event: {device_event}");
                return Err(Error::HandleEventUnknown.into());
            }
        }
        Ok(())
    }

    fn exit_event(&self, _thread_index: usize) -> Option<(EventConsumer, EventNotifier)> {
        let consumer = self.exit_consumer.try_clone().ok()?;
        let notifier = self.exit_notifier.try_clone().ok()?;
        Some((consumer, notifier))
    }
}

#[cfg(test)]
mod tests {
    use virtio_bindings::bindings::virtio_ring::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
    use virtio_queue::{
        desc::{split::Descriptor as SplitDescriptor, RawDescriptor},
        mock::MockSplitQueue,
        Queue,
    };
    use vm_memory::{Address, GuestAddress, GuestMemoryAtomic, GuestMemoryMmap};

    use super::{Error, *};
    use crate::{
        i2c::tests::{update_rdwr_buf, verify_rdwr_buf, DummyDevice},
        AdapterConfig,
    };

    // Prepares a single chain of descriptors
    fn prepare_desc_chain(
        start_addr: GuestAddress,
        buf: &mut [u8],
        flag: u32,
        client_addr: u16,
    ) -> I2cDescriptorChain {
        let mem = &GuestMemoryMmap::<()>::from_ranges(&[(start_addr, 0x1000)]).unwrap();
        let vq = MockSplitQueue::new(mem, 16);
        let mut next_addr = vq.desc_table().total_size() + 0x100;
        let mut index = 0;

        // Out header descriptor
        let out_hdr = VirtioI2cOutHdr {
            addr: From::from(client_addr << 1),
            padding: From::from(0x0),
            flags: From::from(flag),
        };

        let desc_out = SplitDescriptor::new(
            next_addr,
            size_of::<VirtioI2cOutHdr>() as u32,
            VRING_DESC_F_NEXT as u16,
            index + 1,
        );

        mem.write_obj::<VirtioI2cOutHdr>(out_hdr, desc_out.addr())
            .unwrap();
        vq.desc_table()
            .store(index, RawDescriptor::from(desc_out))
            .unwrap();
        next_addr += u64::from(desc_out.len());
        index += 1;

        // Buf descriptor: optional
        if !buf.is_empty() {
            // Set buffer is write-only or not
            let flag = if (flag & VIRTIO_I2C_FLAGS_M_RD) == 0 {
                update_rdwr_buf(buf);
                0
            } else {
                VRING_DESC_F_WRITE
            };

            let desc_buf = SplitDescriptor::new(
                next_addr,
                buf.len() as u32,
                (flag | VRING_DESC_F_NEXT) as u16,
                index + 1,
            );
            mem.write(buf, desc_buf.addr()).unwrap();
            vq.desc_table()
                .store(index, RawDescriptor::from(desc_buf))
                .unwrap();
            next_addr += u64::from(desc_buf.len());
            index += 1;
        }

        // In response descriptor
        let desc_in = SplitDescriptor::new(
            next_addr,
            size_of::<u8>() as u32,
            VRING_DESC_F_WRITE as u16,
            0,
        );
        vq.desc_table()
            .store(index, RawDescriptor::from(desc_in))
            .unwrap();

        // Put the descriptor index 0 in the first available ring position.
        mem.write_obj(0u16, vq.avail_addr().unchecked_add(4))
            .unwrap();

        // Set `avail_idx` to 1.
        mem.write_obj(1u16, vq.avail_addr().unchecked_add(2))
            .unwrap();

        // Create descriptor chain from pre-filled memory
        vq.create_queue::<Queue>()
            .unwrap()
            .iter(GuestMemoryAtomic::new(mem.clone()).memory())
            .unwrap()
            .next()
            .unwrap()
    }

    // Validate descriptor chains after processing them, checks pass/failure of
    // operation and the value of the buffers updated by the `DummyDevice`.
    type Backend = VhostUserI2cBackend<I2cMap<DummyDevice>>;

    fn validate_desc_chains(desc_chains: Vec<I2cDescriptorChain>, status: u8) {
        for desc_chain in desc_chains {
            let descriptors: Vec<_> = desc_chain.clone().collect();

            let in_hdr = desc_chain
                .memory()
                .read_obj::<VirtioI2cInHdr>(descriptors[descriptors.len() - 1].addr())
                .unwrap();

            // Operation result should match expected status.
            assert_eq!(in_hdr.status, status);

            let out_hdr = desc_chain
                .memory()
                .read_obj::<VirtioI2cOutHdr>(descriptors[0].addr())
                .unwrap();

            if (out_hdr.flags.to_native() & VIRTIO_I2C_FLAGS_M_RD) != 0 && descriptors.len() == 3 {
                let mut buf = vec![0; descriptors[1].len() as usize];
                desc_chain
                    .memory()
                    .read(&mut buf, descriptors[1].addr())
                    .unwrap();

                // Verify the content of the read-buffer
                verify_rdwr_buf(&buf);
            }
        }
    }

    // Prepares list of dummy descriptors, their content isn't significant
    fn prepare_desc_chain_dummy(
        addr: Option<Vec<u64>>,
        flags: Vec<u16>,
        len: Vec<u32>,
    ) -> I2cDescriptorChain {
        let mem = &GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap();
        let vq = MockSplitQueue::new(mem, 16);

        for (i, flag) in flags.iter().enumerate() {
            let mut f: u16 = if i == flags.len() - 1 {
                0
            } else {
                VRING_DESC_F_NEXT as u16
            };
            f |= flag;

            let offset = match addr {
                Some(ref addr) => addr[i],
                _ => 0x100,
            };

            let desc = RawDescriptor::from(SplitDescriptor::new(offset, len[i], f, (i + 1) as u16));
            vq.desc_table().store(i as u16, desc).unwrap();
        }

        // Put the descriptor index 0 in the first available ring position.
        mem.write_obj(0u16, vq.avail_addr().unchecked_add(4))
            .unwrap();

        // Set `avail_idx` to 1.
        mem.write_obj(1u16, vq.avail_addr().unchecked_add(2))
            .unwrap();

        // Create descriptor chain from pre-filled memory
        vq.create_queue::<Queue>()
            .unwrap()
            .iter(GuestMemoryAtomic::new(mem.clone()).memory())
            .unwrap()
            .next()
            .unwrap()
    }

    #[test]
    fn process_requests_success() {
        let device_config = AdapterConfig::try_from("1:4,2:32:21,5:10:23").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let vring = VringRwLock::new(mem, 0x1000).unwrap();

        // Descriptor chain size zero, shouldn't fail
        backend
            .process_requests(Vec::<I2cDescriptorChain>::new(), &vring)
            .unwrap();

        // Valid single read descriptor
        let mut buf: Vec<u8> = vec![0; 30];
        let desc_chain = prepare_desc_chain(GuestAddress(0), &mut buf, VIRTIO_I2C_FLAGS_M_RD, 4);
        let desc_chains = vec![desc_chain];

        backend
            .process_requests(desc_chains.clone(), &vring)
            .unwrap();
        validate_desc_chains(desc_chains, VIRTIO_I2C_MSG_OK);

        // Valid single write descriptor
        let mut buf: Vec<u8> = vec![0; 30];
        let desc_chain = prepare_desc_chain(GuestAddress(0), &mut buf, 0, 4);
        let desc_chains = vec![desc_chain];

        backend
            .process_requests(desc_chains.clone(), &vring)
            .unwrap();
        validate_desc_chains(desc_chains, VIRTIO_I2C_MSG_OK);

        // Valid mixed read-write descriptors
        let mut buf: Vec<Vec<u8>> = vec![vec![0; 30]; 6];
        let desc_chains = vec![
            // Write
            prepare_desc_chain(GuestAddress(0), &mut buf[0], 0, 4),
            // Read
            prepare_desc_chain(GuestAddress(0), &mut buf[1], VIRTIO_I2C_FLAGS_M_RD, 4),
            // Write
            prepare_desc_chain(GuestAddress(0), &mut buf[2], 0, 4),
            // Read
            prepare_desc_chain(GuestAddress(0), &mut buf[3], VIRTIO_I2C_FLAGS_M_RD, 4),
            // Write
            prepare_desc_chain(GuestAddress(0), &mut buf[4], 0, 4),
            // Read
            prepare_desc_chain(GuestAddress(0), &mut buf[5], VIRTIO_I2C_FLAGS_M_RD, 4),
        ];

        backend
            .process_requests(desc_chains.clone(), &vring)
            .unwrap();
        validate_desc_chains(desc_chains, VIRTIO_I2C_MSG_OK);
    }

    // A bus that fills in the reads and then moves every request one place
    // back, which it can do with the slice transfer() is given.
    struct UnrulyBus;

    impl I2cBus for UnrulyBus {
        fn transfer(&self, reqs: &mut [I2cReq]) -> std::result::Result<(), TransferError> {
            for req in reqs.iter_mut() {
                if req.is_read() {
                    req.buf_mut().fill(0xaa);
                }
            }
            reqs.rotate_left(1);
            Ok(())
        }
    }

    #[test]
    fn process_requests_unruly_bus() {
        let backend = VhostUserI2cBackend::new(Arc::new(UnrulyBus)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let vring = VringRwLock::new(mem, 0x1000).unwrap();

        // A 4-byte write, a 4-byte read and a 30-byte read: the write gets
        // the short read's request, the short read the long one's.
        let mut write_buf: Vec<u8> = vec![0; 4];
        let write = prepare_desc_chain(GuestAddress(0), &mut write_buf, 0, 4);
        let mut read_buf: Vec<u8> = vec![0; 4];
        let read = prepare_desc_chain(GuestAddress(0), &mut read_buf, VIRTIO_I2C_FLAGS_M_RD, 4);
        let mut long_buf: Vec<u8> = vec![0; 30];
        let long = prepare_desc_chain(GuestAddress(0), &mut long_buf, VIRTIO_I2C_FLAGS_M_RD, 4);
        let write_descs: Vec<_> = write.clone().collect();
        let read_descs: Vec<_> = read.clone().collect();
        backend
            .process_requests(vec![write.clone(), read.clone(), long], &vring)
            .unwrap();

        // The write's buffer, which the device only reads, is left alone.
        let mut written = vec![0; 4];
        write
            .memory()
            .read(&mut written, write_descs[1].addr())
            .unwrap();
        assert_eq!(written, write_buf);

        // Nothing is written past the short read's status byte.
        let past = read_descs[2].addr().unchecked_add(1);
        assert_eq!(read.memory().read_obj::<u8>(past).unwrap(), 0);
    }

    #[test]
    fn process_requests_groups() {
        let device_config = AdapterConfig::try_from("1:4").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let vring = VringRwLock::new(mem, 0x1000).unwrap();

        // A zero-length request, which DummyDevice fails, alone in its group;
        // then a write-read group.
        let mut buf: Vec<Vec<u8>> = vec![vec![], vec![0; 30], vec![0; 30]];
        let failing = vec![prepare_desc_chain(GuestAddress(0), &mut buf[0], 0, 4)];
        let write_read = vec![
            prepare_desc_chain(GuestAddress(0), &mut buf[1], VIRTIO_I2C_FLAGS_FAIL_NEXT, 4),
            prepare_desc_chain(GuestAddress(0), &mut buf[2], VIRTIO_I2C_FLAGS_M_RD, 4),
        ];
        backend
            .process_requests([failing.clone(), write_read.clone()].concat(), &vring)
            .unwrap();
        validate_desc_chains(failing, VIRTIO_I2C_MSG_ERR);
        validate_desc_chains(write_read, VIRTIO_I2C_MSG_OK);

        // A group still open at the end is transferred.
        let mut buf: Vec<u8> = vec![0; 30];
        let open = vec![prepare_desc_chain(
            GuestAddress(0),
            &mut buf,
            VIRTIO_I2C_FLAGS_FAIL_NEXT | VIRTIO_I2C_FLAGS_M_RD,
            4,
        )];
        backend.process_requests(open.clone(), &vring).unwrap();
        validate_desc_chains(open, VIRTIO_I2C_MSG_OK);
    }

    #[test]
    fn process_requests_used_len() {
        let device_config = AdapterConfig::try_from("1:4").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let used = GuestAddress(0x300);
        let vring = VringRwLock::new(mem.clone(), 16).unwrap();
        vring.set_queue_size(16);
        vring.set_queue_info(0x100, 0x200, used.0).unwrap();
        vring.set_queue_ready(true);

        let mut write_buf: Vec<u8> = vec![0; 30];
        let mut read_buf: Vec<u8> = vec![0; 30];
        let desc_chains = vec![
            prepare_desc_chain(GuestAddress(0), &mut write_buf, 0, 4),
            prepare_desc_chain(GuestAddress(0), &mut read_buf, VIRTIO_I2C_FLAGS_M_RD, 4),
        ];
        backend.process_requests(desc_chains, &vring).unwrap();

        // The used ring's elements follow its flags and index: id, then len.
        let used_len = |i: u64| {
            mem.memory()
                .read_obj::<u32>(used.unchecked_add(4 + 8 * i + 4))
                .unwrap()
        };
        // The write: only the status byte.
        assert_eq!(used_len(0), 1);
        // The read: the buffer and the status byte.
        assert_eq!(used_len(1), 31);
    }

    #[test]
    fn process_requests_bad_chain() {
        let device_config = AdapterConfig::try_from("1:4").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let used = GuestAddress(0x300);
        let vring = VringRwLock::new(mem.clone(), 16).unwrap();
        vring.set_queue_size(16);
        vring.set_queue_info(0x100, 0x200, used.0).unwrap();
        vring.set_queue_ready(true);
        let used_lens = || {
            let mem = mem.memory();
            let idx: u16 = mem.read_obj(used.unchecked_add(2)).unwrap();
            (0..u64::from(idx))
                .map(|i| {
                    mem.read_obj::<u32>(used.unchecked_add(4 + 8 * i + 4))
                        .unwrap()
                })
                .collect::<Vec<_>>()
        };

        // A valid write; a write whose group goes on into a chain of four
        // descriptors; a valid read.
        let mut buf: Vec<Vec<u8>> = vec![vec![0; 30]; 3];
        let first = prepare_desc_chain(GuestAddress(0), &mut buf[0], 0, 4);
        let grouped =
            prepare_desc_chain(GuestAddress(0), &mut buf[1], VIRTIO_I2C_FLAGS_FAIL_NEXT, 4);
        let four = prepare_desc_chain_dummy(
            None,
            vec![0, 0, VRING_DESC_F_WRITE as u16, VRING_DESC_F_WRITE as u16],
            vec![size_of::<VirtioI2cOutHdr>() as u32, 1, 1, 1],
        );
        let last = prepare_desc_chain(GuestAddress(0), &mut buf[2], VIRTIO_I2C_FLAGS_M_RD, 4);
        backend
            .process_requests(
                vec![first.clone(), grouped.clone(), four.clone(), last.clone()],
                &vring,
            )
            .unwrap();

        // Every chain is returned. The bad one, which has a writable last
        // descriptor, and the rest of its group fail; the others are served.
        assert_eq!(used_lens(), vec![1, 1, 1, 31]);
        validate_desc_chains(vec![first, last], VIRTIO_I2C_MSG_OK);
        validate_desc_chains(vec![grouped], VIRTIO_I2C_MSG_ERR);
        let descriptors: Vec<_> = four.clone().collect();
        assert_eq!(
            four.memory().read_obj::<u8>(descriptors[3].addr()).unwrap(),
            VIRTIO_I2C_MSG_ERR
        );

        // A bad chain without a writable last descriptor is returned with
        // nothing written.
        let readable = prepare_desc_chain_dummy(
            None,
            vec![0, 0, 0],
            vec![size_of::<VirtioI2cOutHdr>() as u32, 1, 1],
        );
        backend.process_requests(vec![readable], &vring).unwrap();
        assert_eq!(used_lens().last(), Some(&0));
    }

    #[test]
    fn process_requests_buffer_too_long() {
        let device_config = AdapterConfig::try_from("1:4").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let vring = VringRwLock::new(mem, 0x1000).unwrap();

        for (len, refused) in [
            (u32::from(u16::MAX), false),
            (u32::from(u16::MAX) + 1, true),
            (0x1000_0000, true),
            (0xffff_0000, true),
        ] {
            // A read buffer at an address no memory backs, which only the
            // write-back after the transfer would notice.
            let addr: Vec<u64> = vec![0x800, 0x10_0000, 0x900];
            let flags: Vec<u16> = vec![0, VRING_DESC_F_WRITE as u16, VRING_DESC_F_WRITE as u16];
            let lens: Vec<u32> = vec![size_of::<VirtioI2cOutHdr>() as u32, len, 1];
            let desc_chain = prepare_desc_chain_dummy(Some(addr), flags, lens);
            let out_hdr = VirtioI2cOutHdr {
                addr: From::from(1 << 1),
                padding: From::from(0x0),
                flags: From::from(VIRTIO_I2C_FLAGS_M_RD),
            };
            desc_chain
                .memory()
                .write_obj(out_hdr, GuestAddress(0x800))
                .unwrap();

            match Backend::parse_request(&desc_chain) {
                Ok((req, _)) => {
                    assert!(!refused);
                    assert_eq!(u32::from(req.len), len);
                    assert_eq!(req.buf.len() as u32, len);
                }
                Err(e) => {
                    assert_eq!(e, Error::BufferTooLong(len));
                    assert!(refused);
                }
            }

            backend
                .process_requests(vec![desc_chain.clone()], &vring)
                .unwrap();
            let status: u8 = desc_chain.memory().read_obj(GuestAddress(0x900)).unwrap();
            assert_eq!(status, VIRTIO_I2C_MSG_ERR);
        }
    }

    #[test]
    fn process_requests_failure() {
        let device_config = AdapterConfig::try_from("1:4,2:32:21,5:10:23").unwrap();
        let i2c_map = I2cMap::<DummyDevice>::new(&device_config).unwrap();
        let backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();
        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        let vring = VringRwLock::new(mem, 0x1000).unwrap();

        // One descriptors
        let flags: Vec<u16> = vec![0];
        let len: Vec<u32> = vec![0];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedDescriptorCount(1))
        );

        // Four descriptors
        let flags: Vec<u16> = vec![0, 0, 0, 0];
        let len: Vec<u32> = vec![0, 0, 0, 0];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedDescriptorCount(4))
        );

        // Write only out hdr
        let flags: Vec<u16> = vec![VRING_DESC_F_WRITE as u16, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            1,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedWriteOnlyDescriptor(0))
        );

        // Invalid out hdr length
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![100, 1, size_of::<u8>() as u32];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedDescriptorSize(
                size_of::<VirtioI2cOutHdr>(),
                100
            ))
        );

        // Invalid out hdr address
        let addr: Vec<u64> = vec![0x10000, 0, 0];
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            1,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(Some(addr), flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::DescriptorReadFailed)
        );

        // Read only in hdr
        let flags: Vec<u16> = vec![0, 0, 0];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            1,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedReadableDescriptor(2))
        );

        // Invalid in hdr length
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![size_of::<VirtioI2cOutHdr>() as u32, 1, 100];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedDescriptorSize(size_of::<u8>(), 100))
        );

        // Invalid in hdr address
        let addr: Vec<u64> = vec![0, 0, 0x10000];
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            1,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(Some(addr), flags, len);
        backend.process_requests(vec![desc_chain], &vring).unwrap();

        // Invalid buf length
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            0,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedDescriptorSize(1, 0))
        );

        // Invalid buf address
        let addr: Vec<u64> = vec![0, 0x10000, 0];
        let flags: Vec<u16> = vec![0, 0, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            1,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(Some(addr), flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::DescriptorReadFailed)
        );

        // Write only buf for write operation
        let flags: Vec<u16> = vec![0, VRING_DESC_F_WRITE as u16, VRING_DESC_F_WRITE as u16];
        let len: Vec<u32> = vec![
            size_of::<VirtioI2cOutHdr>() as u32,
            10,
            size_of::<u8>() as u32,
        ];
        let desc_chain = prepare_desc_chain_dummy(None, flags, len);
        assert_eq!(
            Backend::parse_request(&desc_chain).err(),
            Some(Error::UnexpectedWriteOnlyDescriptor(1))
        );

        // Missing buffer for I2C rdwr transfer
        let mut buf = Vec::<u8>::new();
        let desc_chain = prepare_desc_chain(GuestAddress(0), &mut buf, VIRTIO_I2C_FLAGS_M_RD, 4);
        let desc_chains = vec![desc_chain];

        backend
            .process_requests(desc_chains.clone(), &vring)
            .unwrap();
        validate_desc_chains(desc_chains, VIRTIO_I2C_MSG_ERR);
    }

    #[test]
    fn verify_backend() {
        let device_config = AdapterConfig::try_from("1:4,2:32:21,5:10:23").unwrap();
        let i2c_map: I2cMap<DummyDevice> = I2cMap::new(&device_config).unwrap();
        let mut backend = VhostUserI2cBackend::new(Arc::new(i2c_map)).unwrap();

        assert_eq!(backend.num_queues(), NUM_QUEUES);
        assert_eq!(backend.max_queue_size(), QUEUE_SIZE);
        assert_eq!(backend.features(), 0x171000001);
        assert_eq!(backend.protocol_features(), VhostUserProtocolFeatures::MQ);

        assert_eq!(backend.queues_per_thread(), vec![0xffff_ffff]);
        assert_eq!(backend.get_config(0, 0), vec![]);

        backend.set_event_idx(true);
        assert!(backend.event_idx);

        assert!(backend.exit_event(0).is_some());

        let mem = GuestMemoryAtomic::new(
            GuestMemoryMmap::<()>::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
        );
        backend.update_memory(mem.clone()).unwrap();

        let vring = VringRwLock::new(mem, 0x1000).unwrap();
        vring.set_queue_info(0x100, 0x200, 0x300).unwrap();
        vring.set_queue_ready(true);

        assert_eq!(
            backend
                .handle_event(0, EventSet::OUT, &[vring.clone()], 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Other
        );

        assert_eq!(
            backend
                .handle_event(1, EventSet::IN, &[vring.clone()], 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Other
        );

        // Hit the loop part
        backend.set_event_idx(true);
        backend
            .handle_event(0, EventSet::IN, &[vring.clone()], 0)
            .unwrap();

        // Hit the non-loop part
        backend.set_event_idx(false);
        backend.handle_event(0, EventSet::IN, &[vring], 0).unwrap();
    }
}
