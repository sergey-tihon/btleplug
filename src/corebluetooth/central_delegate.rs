// btleplug Source Code File
//
// Copyright 2020 Nonpolynomial Labs LLC. All rights reserved.
//
// Licensed under the BSD 3-Clause license. See LICENSE file in the project root
// for full license information.
//
// Some portions of this file are taken and/or modified from blurmac
// (https://github.com/servo/devices), using a BSD 3-Clause license under the
// following copyright:
//
// Copyright (c) 2017 Akos Kiss.
//
// Licensed under the BSD 3-Clause License
// <LICENSE.md or https://opensource.org/licenses/BSD-3-Clause>.
// This file may not be copied, modified, or distributed except
// according to those terms.

use super::internal::{CoreBluetoothReply, CoreBluetoothReplyStateShared};
use super::utils::nsstring_to_string;
use super::utils::{core_bluetooth::cbuuid_to_uuid, nsuuid_to_uuid};
use futures::channel::mpsc::Sender;
use futures::sink::SinkExt;
use log::{error, trace, warn};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, ClassType, DefinedClass, Message, define_class, msg_send, rc::Retained};
use objc2_core_bluetooth::{
    CBAdvertisementDataLocalNameKey, CBAdvertisementDataManufacturerDataKey,
    CBAdvertisementDataServiceDataKey, CBAdvertisementDataServiceUUIDsKey,
    CBAdvertisementDataTxPowerLevelKey, CBAttribute, CBCentralManager, CBCentralManagerDelegate,
    CBCharacteristic, CBCharacteristicProperties, CBDescriptor, CBManagerState, CBPeripheral,
    CBPeripheralDelegate, CBPeripheralState, CBService, CBUUID,
};
use objc2_foundation::{
    NSArray, NSCopying, NSData, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol,
    NSString,
};
use std::convert::TryInto;
use std::{
    collections::HashMap,
    fmt::{self, Debug, Formatter},
    ops::Deref,
    ptr,
    sync::{Arc, Mutex, Weak},
};
use uuid::Uuid;

pub enum CentralDelegateEvent {
    DidUpdateState {
        state: CBManagerState,
    },
    DiscoveredPeripheral {
        cbperipheral: Retained<CBPeripheral>,
        advertisement_name: Option<String>,
    },
    DiscoveredServices {
        peripheral_uuid: Uuid,
        services: HashMap<Uuid, Retained<CBService>>,
        error: Option<String>,
    },
    ManufacturerData {
        peripheral_uuid: Uuid,
        manufacturer_id: u16,
        data: Vec<u8>,
        rssi: i16,
    },
    ServiceData {
        peripheral_uuid: Uuid,
        service_data: HashMap<Uuid, Vec<u8>>,
        rssi: i16,
    },
    Services {
        peripheral_uuid: Uuid,
        service_uuids: Vec<Uuid>,
        rssi: i16,
    },
    ServicesModified {
        peripheral_uuid: Uuid,
        invalidated_services: Vec<Uuid>,
    },
    // DiscoveredIncludedServices(Uuid, HashMap<Uuid, Retained<CBService>>),
    DiscoveredCharacteristics {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        /// Characteristic UUID to CBCharacteristic
        characteristics: HashMap<Uuid, Retained<CBCharacteristic>>,
        /// True if CB reported an error; `characteristics` is then an empty
        /// placeholder, not the service's real (possibly now-empty) set.
        error: bool,
    },
    DiscoveredCharacteristicDescriptors {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        characteristic_uuid: Uuid,
        descriptors: HashMap<Uuid, Retained<CBDescriptor>>,
        /// True if CB reported an error; `descriptors` is then an empty
        /// placeholder, not the characteristic's real (possibly now-empty) set.
        error: bool,
    },
    ConnectedDevice {
        peripheral_uuid: Uuid,
    },
    ConnectionFailed {
        peripheral_uuid: Uuid,
        error_description: Option<String>,
    },
    DisconnectedDevice {
        peripheral_uuid: Uuid,
    },
    CharacteristicNotificationStateUpdated {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        characteristic_uuid: Uuid,
        native_characteristic: Retained<CBCharacteristic>,
        error: Option<String>,
    },
    CharacteristicNotified(CharacteristicValueUpdate),
    CharacteristicWritten {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        characteristic_uuid: Uuid,
        error: Option<String>,
    },
    DescriptorNotified {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        characteristic_uuid: Uuid,
        descriptor_uuid: Uuid,
        data: Vec<u8>,
        error: Option<String>,
    },
    DescriptorWritten {
        peripheral_uuid: Uuid,
        service_uuid: Uuid,
        characteristic_uuid: Uuid,
        descriptor_uuid: Uuid,
        error: Option<String>,
    },
    TxPowerLevel {
        peripheral_uuid: Uuid,
        tx_power_level: i16,
    },
    DidReadRssi {
        peripheral_uuid: Uuid,
        rssi: i16,
        error: Option<String>,
    },
    ReadyToSendWriteWithoutResponse {
        peripheral_uuid: Uuid,
    },
}

pub(super) struct CharacteristicValueUpdate {
    pub peripheral_uuid: Uuid,
    pub service_uuid: Uuid,
    pub characteristic_uuid: Uuid,
    pub peripheral: Retained<CBPeripheral>,
    pub service: Retained<CBService>,
    pub characteristic: Retained<CBCharacteristic>,
    pub generation: Option<Arc<()>>,
    pub data: Vec<u8>,
    pub error: Option<String>,
}

impl Debug for CentralDelegateEvent {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            CentralDelegateEvent::DidUpdateState { state } => f
                .debug_struct("CentralDelegateEvent")
                .field("state", state)
                .finish(),
            CentralDelegateEvent::DiscoveredPeripheral {
                cbperipheral,
                advertisement_name,
            } => f
                .debug_struct("CentralDelegateEvent")
                .field("cbperipheral", cbperipheral.deref())
                .field("advertisement_name", advertisement_name)
                .finish(),
            CentralDelegateEvent::DiscoveredServices {
                peripheral_uuid,
                services,
                error,
            } => f
                .debug_struct("DiscoveredServices")
                .field("peripheral_uuid", peripheral_uuid)
                .field("services", &services.keys().collect::<Vec<_>>())
                .field("error", error)
                .finish(),
            CentralDelegateEvent::DiscoveredCharacteristics {
                peripheral_uuid,
                service_uuid,
                characteristics,
                error,
            } => f
                .debug_struct("DiscoveredCharacteristics")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuid", service_uuid)
                .field(
                    "characteristics",
                    &characteristics.keys().collect::<Vec<_>>(),
                )
                .field("error", error)
                .finish(),
            CentralDelegateEvent::DiscoveredCharacteristicDescriptors {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptors,
                error,
            } => f
                .debug_struct("DiscoveredCharacteristicDescriptors")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuid", service_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .field("descriptors", &descriptors.keys().collect::<Vec<_>>())
                .field("error", error)
                .finish(),
            CentralDelegateEvent::ConnectedDevice { peripheral_uuid } => f
                .debug_struct("ConnectedDevice")
                .field("peripheral_uuid", peripheral_uuid)
                .finish(),
            CentralDelegateEvent::ConnectionFailed {
                peripheral_uuid,
                error_description,
            } => f
                .debug_struct("ConnectionFailed")
                .field("peripheral_uuid", peripheral_uuid)
                .field("error_description", error_description)
                .finish(),
            CentralDelegateEvent::DisconnectedDevice { peripheral_uuid } => f
                .debug_struct("DisconnectedDevice")
                .field("peripheral_uuid", peripheral_uuid)
                .finish(),
            CentralDelegateEvent::CharacteristicNotificationStateUpdated {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                ..
            } => f
                .debug_struct("CharacteristicNotificationStateUpdated")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuid", service_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .finish(),
            CentralDelegateEvent::CharacteristicNotified(CharacteristicValueUpdate {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                data,
                ..
            }) => f
                .debug_struct("CharacteristicNotified")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuid", service_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .field("data", data)
                .finish(),
            CentralDelegateEvent::CharacteristicWritten {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                ..
            } => f
                .debug_struct("CharacteristicWritten")
                .field("service_uuid", service_uuid)
                .field("peripheral_uuid", peripheral_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .finish(),
            CentralDelegateEvent::ManufacturerData {
                peripheral_uuid,
                manufacturer_id,
                data,
                rssi,
            } => f
                .debug_struct("ManufacturerData")
                .field("peripheral_uuid", peripheral_uuid)
                .field("manufacturer_id", manufacturer_id)
                .field("data", data)
                .field("rssi", rssi)
                .finish(),
            CentralDelegateEvent::ServiceData {
                peripheral_uuid,
                service_data,
                rssi,
            } => f
                .debug_struct("ServiceData")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_data", service_data)
                .field("rssi", rssi)
                .finish(),
            CentralDelegateEvent::Services {
                peripheral_uuid,
                service_uuids,
                rssi,
            } => f
                .debug_struct("Services")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuids", service_uuids)
                .field("rssi", rssi)
                .finish(),
            CentralDelegateEvent::ServicesModified {
                peripheral_uuid,
                invalidated_services,
            } => f
                .debug_struct("ServicesModified")
                .field("peripheral_uuid", peripheral_uuid)
                .field("invalidated_services", invalidated_services)
                .finish(),
            CentralDelegateEvent::DescriptorNotified {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptor_uuid,
                data,
                ..
            } => f
                .debug_struct("DescriptorNotified")
                .field("peripheral_uuid", peripheral_uuid)
                .field("service_uuid", service_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .field("descriptor_uuid", descriptor_uuid)
                .field("data", data)
                .finish(),
            CentralDelegateEvent::DescriptorWritten {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptor_uuid,
                ..
            } => f
                .debug_struct("DescriptorWritten")
                .field("service_uuid", service_uuid)
                .field("peripheral_uuid", peripheral_uuid)
                .field("characteristic_uuid", characteristic_uuid)
                .field("descriptor_uuid", descriptor_uuid)
                .finish(),
            CentralDelegateEvent::TxPowerLevel {
                peripheral_uuid,
                tx_power_level,
            } => f
                .debug_struct("TxPowerLevel")
                .field("peripheral_uuid", peripheral_uuid)
                .field("tx_power_level", tx_power_level)
                .finish(),
            CentralDelegateEvent::DidReadRssi {
                peripheral_uuid,
                rssi,
                ..
            } => f
                .debug_struct("DidReadRssi")
                .field("peripheral_uuid", peripheral_uuid)
                .field("rssi", rssi)
                .finish(),
            CentralDelegateEvent::ReadyToSendWriteWithoutResponse { peripheral_uuid } => f
                .debug_struct("ReadyToSendWriteWithoutResponse")
                .field("peripheral_uuid", peripheral_uuid)
                .finish(),
        }
    }
}

#[derive(Debug)]
struct DiscoveryEvidence {
    peripheral: Retained<CBPeripheral>,
    services: Retained<NSArray<CBService>>,
    characteristics: HashMap<Uuid, DiscoveredCharacteristics>,
}

#[derive(Debug)]
struct DiscoveredCharacteristics {
    instances: Retained<NSArray<CBCharacteristic>>,
    generation: Arc<()>,
    reads: Vec<Weak<UniqueRead>>,
}

impl Drop for DiscoveredCharacteristics {
    fn drop(&mut self) {
        for read in self.reads.iter().filter_map(Weak::upgrade) {
            read.complete(CoreBluetoothReply::Err(
                "Characteristic discovery changed during read; rediscovery required".into(),
            ));
        }
    }
}

#[derive(Debug)]
pub(super) struct UniqueRead {
    pub generation: Arc<()>,
    future: Mutex<Option<CoreBluetoothReplyStateShared>>,
}

impl UniqueRead {
    pub(super) fn complete(&self, reply: CoreBluetoothReply) {
        if let Some(future) = self.future.lock().unwrap().take() {
            future.lock().unwrap().set_reply(reply);
        }
    }

    pub(super) fn is_retired(&self) -> bool {
        self.future.lock().unwrap().is_none()
    }

    pub(super) fn is_abandoned(&self) -> bool {
        self.future
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|future| Arc::strong_count(future) == 1)
    }
}

fn has_unique_instance<T: objc2::Message + Deref<Target = CBAttribute>>(
    instances: &NSArray<T>,
    target: &T,
    uuid: Uuid,
) -> bool {
    let mut matches = instances
        .iter()
        .filter(|instance| attribute_uuid(instance) == uuid);
    matches
        .next()
        .is_some_and(|instance| ptr::eq(&*instance, target))
        && matches.next().is_none()
}

#[derive(Debug)]
pub(super) struct CentralDelegateIvars {
    sender: Sender<CentralDelegateEvent>,
    // The native callbacks revoke evidence before publishing events to the Rust loop.
    discovery: Mutex<HashMap<Uuid, DiscoveryEvidence>>,
}

define_class!(
    #[derive(Debug)]
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[ivars = CentralDelegateIvars]
    pub(super) struct CentralDelegate;

    unsafe impl NSObjectProtocol for CentralDelegate {}

    unsafe impl CBCentralManagerDelegate for CentralDelegate {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn delegate_centralmanagerdidupdatestate(&self, central: &CBCentralManager) {
            trace!("delegate_centralmanagerdidupdatestate");
            let state = unsafe { central.state() };
            if state != CBManagerState::PoweredOn {
                self.clear_discovery_evidence();
            }
            self.send_event(CentralDelegateEvent::DidUpdateState { state });
        }

        // #[method(centralManager:willRestoreState:)]
        // fn delegate_centralmanager_willrestorestate(&self, _central: &CBCentralManager, _dict: &NSDictionary<NSString, AnyObject>) {
        //     trace!("delegate_centralmanager_willrestorestate");
        // }

        #[unsafe(method(centralManager:didConnectPeripheral:))]
        fn delegate_centralmanager_didconnectperipheral(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
        ) {
            self.invalidate_discovery(peripheral);
            trace!(
                "delegate_centralmanager_didconnectperipheral {}",
                peripheral_debug(peripheral)
            );
            unsafe { peripheral.setDelegate(Some(ProtocolObject::from_ref(self))) };
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            self.send_event(CentralDelegateEvent::ConnectedDevice { peripheral_uuid });
        }

        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        fn delegate_centralmanager_diddisconnectperipheral_error(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            self.invalidate_discovery(peripheral);
            trace!(
                "delegate_centralmanager_diddisconnectperipheral_error {} (error={:?})",
                peripheral_debug(peripheral),
                error
            );
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            self.send_event(CentralDelegateEvent::DisconnectedDevice { peripheral_uuid });
        }

        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        fn delegate_centralmanager_didfailtoconnectperipheral_error(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            self.invalidate_discovery(peripheral);
            trace!("delegate_centralmanager_didfailtoconnectperipheral_error");
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let error_description = error.map(|error| error.localizedDescription().to_string());
            self.send_event(CentralDelegateEvent::ConnectionFailed {
                peripheral_uuid,
                error_description,
            });
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn delegate_centralmanager_diddiscoverperipheral_advertisementdata_rssi(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            adv_data: &NSDictionary<NSString, AnyObject>,
            rssi: &NSNumber,
        ) {
            trace!(
                "delegate_centralmanager_diddiscoverperipheral_advertisementdata_rssi {}",
                peripheral_debug(peripheral)
            );

            let advertisement_name = adv_data
                .objectForKey(unsafe { CBAdvertisementDataLocalNameKey })
                .and_then(|name| name.downcast::<NSString>().ok())
                .and_then(|name| unsafe { nsstring_to_string(&*name as *const NSString) });

            self.send_event(CentralDelegateEvent::DiscoveredPeripheral {
                cbperipheral: unsafe { Retained::retain(peripheral as *const _ as *mut _) }
                    .unwrap(),
                advertisement_name,
            });

            let rssi_value = rssi.as_i16();

            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);

            let manufacturer_data =
                adv_data.objectForKey(unsafe { CBAdvertisementDataManufacturerDataKey });
            if let Some(manufacturer_data) = manufacturer_data {
                // SAFETY: manufacturer_data is `NSData`
                let manufacturer_data = manufacturer_data.downcast::<NSData>().unwrap();

                if manufacturer_data.len() >= 2 {
                    let manufacturer_data_vec = manufacturer_data.to_vec();
                    let (manufacturer_id, manufacturer_data) = manufacturer_data_vec.split_at(2);

                    self.send_event(CentralDelegateEvent::ManufacturerData {
                        peripheral_uuid,
                        manufacturer_id: u16::from_le_bytes(manufacturer_id.try_into().unwrap()),
                        data: Vec::from(manufacturer_data),
                        rssi: rssi_value,
                    });
                }
            }

            let service_data = adv_data.objectForKey(unsafe { CBAdvertisementDataServiceDataKey });
            if let Some(service_data) = service_data {
                // SAFETY: service_data is `NSDictionary<CBUUID, NSData>`
                let service_data: Retained<NSDictionary<CBUUID, NSData>> =
                    unsafe { Retained::cast_unchecked(service_data) };

                let mut result = HashMap::new();
                for uuid in service_data.keys() {
                    let data = service_data.objectForKey(&uuid).unwrap();
                    result.insert(cbuuid_to_uuid(&uuid), data.to_vec());
                }

                self.send_event(CentralDelegateEvent::ServiceData {
                    peripheral_uuid,
                    service_data: result,
                    rssi: rssi_value,
                });
            }

            let services = adv_data.objectForKey(unsafe { CBAdvertisementDataServiceUUIDsKey });
            if let Some(services) = services {
                // SAFETY: services is `NSArray<CBUUID>`
                let services: Retained<NSArray<CBUUID>> =
                    unsafe { Retained::cast_unchecked(services) };

                let mut service_uuids = Vec::new();
                for uuid in services {
                    service_uuids.push(cbuuid_to_uuid(&uuid));
                }

                self.send_event(CentralDelegateEvent::Services {
                    peripheral_uuid,
                    service_uuids,
                    rssi: rssi_value,
                });
            }

            let tx_power_level = adv_data
                .objectForKey(unsafe { CBAdvertisementDataTxPowerLevelKey })
                .map(|val| val.downcast::<NSNumber>().unwrap().as_i16());

            if let Some(tx_power_level) = tx_power_level {
                self.send_event(CentralDelegateEvent::TxPowerLevel {
                    peripheral_uuid,
                    tx_power_level,
                });
            }
        }
    }

    unsafe impl CBPeripheralDelegate for CentralDelegate {
        #[unsafe(method(peripheral:didDiscoverServices:))]
        fn delegate_peripheral_diddiscoverservices(
            &self,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_diddiscoverservices {} {}",
                peripheral_debug(peripheral),
                localized_description(error)
            );
            let peripheral_uuid = peripheral_uuid(peripheral);
            let services = {
                let mut discovery = self.ivars().discovery.lock().unwrap();
                let services = if error.is_none() {
                    unsafe { peripheral.services() }.unwrap_or_default()
                } else {
                    NSArray::new()
                };
                if let Some(evidence) = discovery.get_mut(&peripheral_uuid)
                    && ptr::eq(&*evidence.peripheral, peripheral)
                {
                    evidence.services = services.copy();
                    evidence.characteristics.clear();
                }
                services
            };
            let mut service_map = HashMap::new();
            for s in services {
                // Primary services are already enumerated here and secondary
                // services are not exposed, so skip included-service discovery.
                unsafe { peripheral.discoverCharacteristics_forService(None, &s) };

                service_map.insert(attribute_uuid(&s), s);
            }
            self.send_event(CentralDelegateEvent::DiscoveredServices {
                peripheral_uuid,
                services: service_map,
                error: error.map(|e| e.localizedDescription().to_string()),
            });
        }

        #[unsafe(method(peripheral:didDiscoverCharacteristicsForService:error:))]
        fn delegate_peripheral_diddiscovercharacteristicsforservice_error(
            &self,
            peripheral: &CBPeripheral,
            service: &CBService,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_diddiscovercharacteristicsforservice_error {} {} {}",
                peripheral_debug(peripheral),
                service_debug(service),
                localized_description(error)
            );
            let peripheral_uuid = peripheral_uuid(peripheral);
            let service_uuid = attribute_uuid(service);
            if error.is_some() {
                warn!(
                    "Error discovering characteristics for service {}, continuing with no characteristics: {}",
                    service_debug(service),
                    localized_description(error)
                );
            }
            let chars = {
                let mut discovery = self.ivars().discovery.lock().unwrap();
                let chars = if error.is_none() {
                    unsafe { service.characteristics() }.unwrap_or_default()
                } else {
                    NSArray::new()
                };
                if let Some(evidence) = discovery.get_mut(&peripheral_uuid)
                    && ptr::eq(&*evidence.peripheral, peripheral)
                    && has_unique_instance(&evidence.services, service, service_uuid)
                {
                    evidence.characteristics.insert(
                        service_uuid,
                        DiscoveredCharacteristics {
                            instances: chars.copy(),
                            generation: Arc::new(()),
                            reads: Vec::new(),
                        },
                    );
                }
                chars
            };
            // Report even on error so the service completes discovery.
            let mut characteristics = HashMap::new();
            for c in chars {
                unsafe { peripheral.discoverDescriptorsForCharacteristic(&c) };
                characteristics.insert(attribute_uuid(&c), c);
            }
            self.send_event(CentralDelegateEvent::DiscoveredCharacteristics {
                peripheral_uuid,
                service_uuid,
                characteristics,
                error: error.is_some(),
            });
        }

        #[unsafe(method(peripheral:didDiscoverDescriptorsForCharacteristic:error:))]
        fn delegate_peripheral_diddiscoverdescriptorsforcharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_diddiscoverdescriptorsforcharacteristic_error {} {} {}",
                peripheral_debug(peripheral),
                characteristic_debug(characteristic),
                localized_description(error)
            );
            // Send the event even on error when the characteristic is associated
            // with a service, so discover_services() can complete.
            let mut descriptors = HashMap::new();
            if error.is_some() {
                warn!(
                    "Error discovering descriptors for characteristic {}, continuing with empty descriptors: {}",
                    characteristic_debug(characteristic),
                    localized_description(error)
                );
            }
            if error.is_none() {
                let descs = unsafe { characteristic.descriptors() }.unwrap_or_default();
                for d in descs {
                    let raw_uuid = unsafe { d.UUID() };
                    let uuid = cbuuid_to_uuid(&raw_uuid);
                    descriptors.insert(uuid, d);
                }
            }
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Descriptor discovery completed for characteristic {} without an associated service",
                    characteristic_debug(characteristic)
                );
                return;
            };
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            self.send_event(CentralDelegateEvent::DiscoveredCharacteristicDescriptors {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptors,
                error: error.is_some(),
            });
        }

        #[unsafe(method(peripheral:didUpdateValueForCharacteristic:error:))]
        fn delegate_peripheral_didupdatevalueforcharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_didupdatevalueforcharacteristic_error {} {} {}",
                peripheral_debug(peripheral),
                characteristic_debug(characteristic),
                localized_description(error)
            );
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Characteristic value update for {} has no associated service",
                    characteristic_debug(characteristic)
                );
                return;
            };
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            let generation = self
                .ivars()
                .discovery
                .lock()
                .unwrap()
                .get(&peripheral_uuid)
                .filter(|evidence| ptr::eq(&*evidence.peripheral, peripheral))
                .and_then(|evidence| evidence.characteristics.get(&service_uuid))
                .map(|discovered| discovered.generation.clone());
            self.send_event(CentralDelegateEvent::CharacteristicNotified(
                CharacteristicValueUpdate {
                    peripheral_uuid,
                    service_uuid,
                    characteristic_uuid,
                    characteristic: characteristic.retain(),
                    service,
                    peripheral: peripheral.retain(),
                    generation,
                    data: get_characteristic_value(characteristic),
                    error: error.map(|e| e.localizedDescription().to_string()),
                },
            ));
        }

        #[unsafe(method(peripheral:didWriteValueForCharacteristic:error:))]
        fn delegate_peripheral_didwritevalueforcharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_didwritevalueforcharacteristic_error {} {} {}",
                peripheral_debug(peripheral),
                characteristic_debug(characteristic),
                localized_description(error)
            );
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Characteristic write for {} has no associated service",
                    characteristic_debug(characteristic)
                );
                return;
            };
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            self.send_event(CentralDelegateEvent::CharacteristicWritten {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                error: error.map(|e| e.localizedDescription().to_string()),
            });
        }

        #[unsafe(method(peripheral:didUpdateNotificationStateForCharacteristic:error:))]
        fn delegate_peripheral_didupdatenotificationstateforcharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            trace!("delegate_peripheral_didupdatenotificationstateforcharacteristic_error");
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Notification state update for {} has no associated service",
                    characteristic_debug(characteristic)
                );
                return;
            };
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            // The callback only reports the outcome of a setNotifyValue
            // request; isNotifying describes the current state and does not
            // identify the requested direction, so the event carries no
            // direction information.
            self.send_event(
                CentralDelegateEvent::CharacteristicNotificationStateUpdated {
                    peripheral_uuid,
                    service_uuid,
                    characteristic_uuid,
                    native_characteristic: characteristic.retain(),
                    error: error.map(|e| e.localizedDescription().to_string()),
                },
            );
        }

        #[unsafe(method(peripheral:didReadRSSI:error:))]
        fn delegate_peripheral_didreadrssi_error(
            &self,
            peripheral: &CBPeripheral,
            rssi: &NSNumber,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_didreadrssi_error {}",
                peripheral_debug(peripheral)
            );
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let rssi_value = rssi.as_i16();
            self.send_event(CentralDelegateEvent::DidReadRssi {
                peripheral_uuid,
                rssi: rssi_value,
                error: error.map(|e| e.localizedDescription().to_string()),
            });
        }

        #[unsafe(method(peripheral:didUpdateValueForDescriptor:error:))]
        fn delegate_peripheral_didupdatevaluefordescriptor_error(
            &self,
            peripheral: &CBPeripheral,
            descriptor: &CBDescriptor,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_didupdatevaluefordescriptor_error {} {} {}",
                peripheral_debug(peripheral),
                descriptor_debug(descriptor),
                localized_description(error)
            );
            let Some(characteristic) = (unsafe { descriptor.characteristic() }) else {
                warn!(
                    "Descriptor value update for {} has no associated characteristic",
                    descriptor_debug(descriptor)
                );
                return;
            };
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Descriptor value update for {} has no associated service",
                    descriptor_debug(descriptor)
                );
                return;
            };
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            let raw_desc_uuid = unsafe { descriptor.UUID() };
            let descriptor_uuid = cbuuid_to_uuid(&raw_desc_uuid);
            let data = if error.is_some() {
                Vec::new()
            } else {
                get_descriptor_value(descriptor)
            };
            self.send_event(CentralDelegateEvent::DescriptorNotified {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptor_uuid,
                data,
                error: error.map(|e| e.localizedDescription().to_string()),
            });
        }

        #[unsafe(method(peripheral:didWriteValueForDescriptor:error:))]
        fn delegate_peripheral_didwritevaluefordescriptor_error(
            &self,
            peripheral: &CBPeripheral,
            descriptor: &CBDescriptor,
            error: Option<&NSError>,
        ) {
            trace!(
                "delegate_peripheral_didwritevaluefordescriptor_error {} {} {}",
                peripheral_debug(peripheral),
                descriptor_debug(descriptor),
                localized_description(error)
            );
            let Some(characteristic) = (unsafe { descriptor.characteristic() }) else {
                warn!(
                    "Descriptor write for {} has no associated characteristic",
                    descriptor_debug(descriptor)
                );
                return;
            };
            let Some(service) = (unsafe { characteristic.service() }) else {
                warn!(
                    "Descriptor write for {} has no associated service",
                    descriptor_debug(descriptor)
                );
                return;
            };
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            let raw_service_uuid = unsafe { service.UUID() };
            let service_uuid = cbuuid_to_uuid(&raw_service_uuid);
            let raw_char_uuid = unsafe { characteristic.UUID() };
            let characteristic_uuid = cbuuid_to_uuid(&raw_char_uuid);
            let raw_desc_uuid = unsafe { descriptor.UUID() };
            let descriptor_uuid = cbuuid_to_uuid(&raw_desc_uuid);
            self.send_event(CentralDelegateEvent::DescriptorWritten {
                peripheral_uuid,
                service_uuid,
                characteristic_uuid,
                descriptor_uuid,
                error: error.map(|e| e.localizedDescription().to_string()),
            });
        }

        #[unsafe(method(peripheral:didModifyServices:))]
        fn delegate_peripheral_didmodifyservices(
            &self,
            peripheral: &CBPeripheral,
            invalidated_services: &NSArray<CBService>,
        ) {
            self.invalidate_discovery(peripheral);
            trace!(
                "delegate_peripheral_didmodifyservices {}",
                peripheral_debug(peripheral),
            );
            // This is a corebluetooth-only event that makes peripheral services unusable until discovery has been performed again.
            // https://developer.apple.com/documentation/corebluetooth/cbperipheraldelegate/peripheral(_:didmodifyservices:)?language=objc
            // Trigger the removal of internal corebluetooth peripheral discovered services. It is also expected that
            // discover_services() will be performed again on the peripheral at the API level as soon as is practical.
            let invalidated_service_uuids: Vec<Uuid> = invalidated_services
                .iter()
                .map(|s| {
                    let raw_uuid = unsafe { s.UUID() };
                    cbuuid_to_uuid(&raw_uuid)
                })
                .collect();
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            self.send_event(CentralDelegateEvent::ServicesModified {
                peripheral_uuid,
                invalidated_services: invalidated_service_uuids,
            });
        }

        #[unsafe(method(peripheralIsReadyToSendWriteWithoutResponse:))]
        fn delegate_peripheral_is_ready_to_send_write_without_response(
            &self,
            peripheral: &CBPeripheral,
        ) {
            trace!(
                "delegate_peripheral_is_ready_to_send_write_without_response {}",
                peripheral_debug(peripheral)
            );
            let id = unsafe { peripheral.identifier() };
            let peripheral_uuid = nsuuid_to_uuid(&id);
            self.send_event(CentralDelegateEvent::ReadyToSendWriteWithoutResponse {
                peripheral_uuid,
            });
        }
    }
);

impl CentralDelegate {
    pub fn new(sender: Sender<CentralDelegateEvent>) -> Retained<Self> {
        let this = CentralDelegate::alloc().set_ivars(CentralDelegateIvars {
            sender,
            discovery: Mutex::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    pub(super) fn discover_services(&self, peripheral: &Retained<CBPeripheral>) -> bool {
        let mut discovery = self.ivars().discovery.lock().unwrap();
        if unsafe { peripheral.state() } != CBPeripheralState::Connected {
            return false;
        }
        discovery.insert(
            peripheral_uuid(peripheral),
            DiscoveryEvidence {
                peripheral: peripheral.clone(),
                services: NSArray::new(),
                characteristics: HashMap::new(),
            },
        );
        unsafe { peripheral.discoverServices(None) };
        true
    }

    pub(super) fn invalidate_discovery(&self, peripheral: &CBPeripheral) {
        let mut discovery = self.ivars().discovery.lock().unwrap();
        let uuid = peripheral_uuid(peripheral);
        if discovery
            .get(&uuid)
            .is_some_and(|evidence| ptr::eq(&*evidence.peripheral, peripheral))
        {
            discovery.remove(&uuid);
        }
    }

    pub(super) fn clear_discovery_evidence(&self) {
        self.ivars().discovery.lock().unwrap().clear();
    }

    pub(super) fn dispatch_unique_read<'a>(
        &self,
        peripheral: &CBPeripheral,
        service: (Uuid, &CBService),
        characteristic: (Uuid, &CBCharacteristic),
        future: &CoreBluetoothReplyStateShared,
        mut previous_generations: impl Iterator<Item = &'a Arc<()>>,
    ) -> Option<Arc<UniqueRead>> {
        self.with_unique_readable_characteristic(
            peripheral,
            service,
            characteristic,
            |discovered| {
                // A callback for a reused object cannot identify which generation dispatched it.
                if previous_generations
                    .any(|previous| !Arc::ptr_eq(previous, &discovered.generation))
                {
                    return None;
                }
                let read = Arc::new(UniqueRead {
                    generation: discovered.generation.clone(),
                    future: Mutex::new(Some(future.clone())),
                });
                discovered.reads.retain(|read| read.strong_count() != 0);
                discovered.reads.push(Arc::downgrade(&read));
                unsafe { peripheral.readValueForCharacteristic(characteristic.1) };
                Some(read)
            },
        )?
    }

    pub(super) fn dispatch_unique_subscription(
        &self,
        peripheral: &CBPeripheral,
        service: (Uuid, &CBService),
        characteristic: (Uuid, &CBCharacteristic),
        dispatch: impl FnOnce(),
    ) -> bool {
        self.with_unique_readable_characteristic(peripheral, service, characteristic, |_| {
            dispatch()
        })
        .is_some()
    }

    pub(super) fn is_current_unique_value_update(
        &self,
        update: &CharacteristicValueUpdate,
    ) -> bool {
        let Some(generation) = &update.generation else {
            return false;
        };
        self.with_unique_readable_characteristic(
            &update.peripheral,
            (update.service_uuid, &update.service),
            (update.characteristic_uuid, &update.characteristic),
            |discovered| Arc::ptr_eq(generation, &discovered.generation),
        ) == Some(true)
    }

    fn with_unique_readable_characteristic<T>(
        &self,
        peripheral: &CBPeripheral,
        (service_uuid, service): (Uuid, &CBService),
        (characteristic_uuid, characteristic): (Uuid, &CBCharacteristic),
        with: impl FnOnce(&mut DiscoveredCharacteristics) -> T,
    ) -> Option<T> {
        // Keep native validation and dispatch ordered with discovery invalidations.
        let mut discovery = self.ivars().discovery.lock().unwrap();
        let evidence = discovery.get_mut(&peripheral_uuid(peripheral))?;
        let discovered = evidence.characteristics.get_mut(&service_uuid)?;
        if ptr::eq(&*evidence.peripheral, peripheral)
            && has_unique_instance(&evidence.services, service, service_uuid)
            && has_unique_instance(&discovered.instances, characteristic, characteristic_uuid)
            && unsafe {
                peripheral.state() == CBPeripheralState::Connected
                    && characteristic
                        .properties()
                        .contains(CBCharacteristicProperties::Read)
                    && characteristic
                        .service()
                        .is_some_and(|actual| ptr::eq(&*actual, service))
                    && peripheral.services().is_some_and(|instances| {
                        has_unique_instance(&instances, service, service_uuid)
                    })
                    && service.characteristics().is_some_and(|instances| {
                        has_unique_instance(&instances, characteristic, characteristic_uuid)
                    })
            }
        {
            Some(with(discovered))
        } else {
            None
        }
    }

    fn send_event(&self, event: CentralDelegateEvent) {
        let mut sender = self.ivars().sender.clone();
        futures::executor::block_on(async {
            if let Err(e) = sender.send(event).await {
                error!("Error sending delegate event: {}", e);
            }
        });
    }
}

fn peripheral_uuid(peripheral: &CBPeripheral) -> Uuid {
    let id = unsafe { peripheral.identifier() };
    nsuuid_to_uuid(&id)
}

fn attribute_uuid(attribute: &CBAttribute) -> Uuid {
    let raw_uuid = unsafe { attribute.UUID() };
    cbuuid_to_uuid(&raw_uuid)
}

fn localized_description(error: Option<&NSError>) -> String {
    if let Some(error) = error {
        error.localizedDescription().to_string()
    } else {
        "".to_string()
    }
}

fn get_characteristic_value(characteristic: &CBCharacteristic) -> Vec<u8> {
    trace!("Getting data!");
    let v = unsafe { characteristic.value() }.map(|value| value.to_vec());
    trace!("BluetoothGATTCharacteristic::get_value -> {:?}", v);
    v.unwrap_or_default()
}

fn get_descriptor_value(descriptor: &CBDescriptor) -> Vec<u8> {
    trace!("Getting data!");
    let v = unsafe { descriptor.value() }.map(|value| {
        let mut clazz = value.class();
        // Find the root class until we reach NSObject
        while let Some(superclass) = clazz.superclass() {
            if superclass == NSObject::class() {
                break;
            }
            clazz = superclass;
        }

        match clazz.name().to_bytes() {
            b"NSString" => {
                let d: Retained<NSString> = value.downcast().unwrap();
                d.to_string().into_bytes()
            }
            b"NSData" => {
                let d: Retained<NSData> = value.downcast().unwrap();
                d.to_vec()
            }
            b"NSNumber" => {
                let d: Retained<NSNumber> = value.downcast().unwrap();
                d.stringValue().to_string().into_bytes()
            }
            _ => {
                error!("Unknown descriptor value class: {:?}", clazz);
                Vec::new()
            }
        }
    });
    trace!("BluetoothGATTDescriptor::get_value -> {:?}", v);
    v.unwrap_or_default()
}

fn peripheral_debug(peripheral: &CBPeripheral) -> String {
    let uuid = unsafe { peripheral.identifier() }.UUIDString();
    match unsafe { peripheral.name() } {
        Some(name) => {
            format!("CBPeripheral({:?}, {})", name.to_string(), uuid)
        }
        _ => {
            format!("CBPeripheral({})", uuid)
        }
    }
}

fn service_debug(service: &CBService) -> String {
    let uuid = unsafe { service.UUID().UUIDString() };
    format!("CBService({})", uuid)
}

fn characteristic_debug(characteristic: &CBCharacteristic) -> String {
    let uuid = unsafe { characteristic.UUID().UUIDString() };
    format!("CBCharacteristic({})", uuid)
}

fn descriptor_debug(descriptor: &CBDescriptor) -> String {
    let uuid = unsafe { descriptor.UUID().UUIDString() };
    format!("CBDescriptor({})", uuid)
}
