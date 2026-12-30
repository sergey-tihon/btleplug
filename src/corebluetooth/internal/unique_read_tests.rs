use super::*;

const SERVICE_UUID: Uuid = Uuid::from_u128(0xf4d6_43fb_c2a5_48e8_ac38_6fb8_dc06_969d);
const CHARACTERISTIC_UUID: Uuid = Uuid::from_u128(0x88ac_36da_b0a0_43c8_b686_3095_5111_4165);

struct UniqueReadFixture {
    peripheral: Retained<TestPeripheral>,
    internal: PeripheralInternal,
    delegate: Retained<CentralDelegate>,
    events: Receiver<CentralDelegateEvent>,
}

impl UniqueReadFixture {
    fn new() -> Self {
        let (peripheral, internal) = new_test_internal(Uuid::from_u128(2));
        // Do not run CBPeripheral's private destruction path, even after a failed assertion.
        std::mem::forget(peripheral.clone());
        peripheral.set_state(CBPeripheralState::Connected);
        let (sender, events) = mpsc::channel(4);
        Self {
            peripheral,
            internal,
            delegate: CentralDelegate::new(sender),
            events,
        }
    }

    fn request_discovery(&mut self) {
        let fut = CoreBluetoothReplyFuture::default();
        self.internal
            .discover_services(&self.delegate, fut.get_state_clone());
    }

    fn set_native_services(&self, services: &[&CBService]) {
        *self.peripheral.ivars().services.lock().unwrap() = Some(NSArray::from_slice(services));
    }

    async fn event(&mut self) -> CentralDelegateEvent {
        tokio::time::timeout(CALLBACK_TIMEOUT, self.events.next())
            .await
            .expect("delegate callback did not emit an event")
            .expect("delegate event channel closed")
    }

    async fn deliver_services(&mut self, error: Option<&NSError>) {
        unsafe {
            self.delegate
                .peripheral_didDiscoverServices(&self.peripheral, error)
        };
        let event = self.event().await;
        let CentralDelegateEvent::DiscoveredServices {
            services, error, ..
        } = event
        else {
            panic!("unexpected event: {event:?}");
        };
        self.internal.set_discovered_services(services, error);
    }

    async fn deliver_characteristics(&mut self, service: &CBService, error: Option<&NSError>) {
        unsafe {
            self.delegate
                .peripheral_didDiscoverCharacteristicsForService_error(
                    &self.peripheral,
                    service,
                    error,
                );
        }
        let event = self.event().await;
        let CentralDelegateEvent::DiscoveredCharacteristics {
            service_uuid,
            characteristics,
            error,
            ..
        } = event
        else {
            panic!("unexpected event: {event:?}");
        };
        self.internal
            .set_characteristics(service_uuid, characteristics, error);
    }

    async fn deliver_value(&mut self, characteristic: &CBCharacteristic) {
        unsafe {
            self.delegate
                .peripheral_didUpdateValueForCharacteristic_error(
                    &self.peripheral,
                    characteristic,
                    None,
                );
        }
        let event = self.event().await;
        let CentralDelegateEvent::CharacteristicNotified(update) = event else {
            panic!("unexpected event: {event:?}");
        };
        self.internal
            .on_characteristic_read(&self.delegate, update)
            .await;
    }

    fn read(&mut self, unique: bool) -> CoreBluetoothReplyFuture {
        let fut = CoreBluetoothReplyFuture::default();
        let target = if unique {
            CharacteristicReadTarget::Unique(SERVICE_UUID, CHARACTERISTIC_UUID)
        } else {
            CharacteristicReadTarget::Legacy(SERVICE_UUID, CHARACTERISTIC_UUID)
        };
        self.internal
            .read_value(&self.delegate, target, fut.get_state_clone());
        fut
    }

    async fn assert_rejected(&mut self) {
        assert!(matches!(
            tokio::time::timeout(CALLBACK_TIMEOUT, self.read(true)).await,
            Ok(CoreBluetoothReply::Err(_)) | Ok(CoreBluetoothReply::NotConnected)
        ));
        assert!(self.take_native_reads().is_empty());
    }

    fn take_native_reads(&self) -> Vec<Retained<CBCharacteristic>> {
        std::mem::take(&mut *self.peripheral.ivars().read_value_calls.lock().unwrap())
    }
}

fn characteristic(properties: CBCharacteristicProperties) -> Retained<CBCharacteristic> {
    Retained::into_super(unsafe {
        CBMutableCharacteristic::initWithType_properties_value_permissions(
            CBMutableCharacteristic::alloc(),
            &uuid_to_cbuuid(CHARACTERISTIC_UUID),
            properties,
            None,
            CBAttributePermissions::Readable,
        )
    })
}

fn service(uuid: Uuid, characteristics: &[&CBCharacteristic]) -> Retained<CBMutableService> {
    let service = unsafe {
        CBMutableService::initWithType_primary(
            CBMutableService::alloc(),
            &uuid_to_cbuuid(uuid),
            true,
        )
    };
    unsafe { service.setCharacteristics(Some(&NSArray::from_slice(characteristics))) };
    service
}

#[tokio::test]
async fn read_unique_characteristic_rejects_duplicate_native_services() {
    let mut fixture = UniqueReadFixture::new();
    let first = service(
        SERVICE_UUID,
        &[&characteristic(CBCharacteristicProperties::Read)],
    );
    let selected = characteristic(CBCharacteristicProperties::Read);
    let second = service(SERVICE_UUID, &[&selected]);
    fixture.set_native_services(&[&first, &second]);
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&first, None).await;
    fixture.deliver_characteristics(&second, None).await;

    assert_eq!(
        fixture.internal.services.len(),
        1,
        "legacy UUID map collapsed the services"
    );
    fixture.assert_rejected().await;
    fixture.set_native_services(&[&second]);
    fixture.assert_rejected().await; // A changed live array is not a successful discovery.

    let mut legacy = fixture.read(false);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*selected));
    assert_pending(&mut legacy, "legacy read still dispatches").await;
}

#[tokio::test]
async fn read_unique_characteristic_rejects_duplicate_native_characteristics() {
    let mut fixture = UniqueReadFixture::new();
    let readable = characteristic(CBCharacteristicProperties::Read);
    let notify_only = characteristic(CBCharacteristicProperties::Notify);
    let service = service(SERVICE_UUID, &[&notify_only, &readable]);
    fixture.set_native_services(&[&service]);
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&service, None).await;

    assert_eq!(
        fixture.internal.services[&SERVICE_UUID]
            .characteristics
            .len(),
        1
    );
    fixture.assert_rejected().await;
    unsafe { service.setCharacteristics(Some(&NSArray::from_slice(&[&*readable]))) };
    fixture.assert_rejected().await;
}

#[tokio::test]
async fn read_unique_characteristic_dispatches_for_exact_native_instance() {
    let mut fixture = UniqueReadFixture::new();
    let selected = characteristic(CBCharacteristicProperties::Read);
    let target = service(SERVICE_UUID, &[&selected]);
    let other_uuid = Uuid::from_u128(42);
    let other = service(
        other_uuid,
        &[&characteristic(CBCharacteristicProperties::Read)],
    );
    let other_duplicate = service(other_uuid, &[]);
    fixture.set_native_services(&[&target, &other, &other_duplicate]);
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&target, None).await;
    fixture.deliver_characteristics(&other, None).await;

    let mut read = fixture.read(true);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*selected));
    assert_pending(&mut read, "native read awaits its callback").await;

    fixture.request_discovery();
    fixture.assert_rejected().await; // Starting rediscovery revokes the last successful round.
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, read).await,
        Ok(CoreBluetoothReply::Err(_))
    ));
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&target, None).await;
    fixture.assert_rejected().await; // The reused object still owes its old callback.
    fixture.deliver_value(&selected).await;
    let _read = fixture.read(true);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*selected));
}

#[tokio::test]
async fn read_unique_characteristic_ignores_replaced_native_value_callback() {
    let mut fixture = UniqueReadFixture::new();
    let with_value = |byte| {
        let characteristic =
            characteristic(CBCharacteristicProperties::Read | CBCharacteristicProperties::Notify)
                .downcast::<CBMutableCharacteristic>()
                .unwrap();
        unsafe { characteristic.setValue(Some(&NSData::from_vec(vec![byte]))) };
        Retained::into_super(characteristic)
    };
    let old = with_value(0xA1);
    let old_service = service(SERVICE_UUID, &[&old]);
    fixture.set_native_services(&[&old_service]);
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&old_service, None).await;
    let old_read = fixture.read(true);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*old));

    let replacement = with_value(0xB2);
    let replacement_service = service(SERVICE_UUID, &[&replacement]);
    fixture.set_native_services(&[&replacement_service]);
    fixture.request_discovery();
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, old_read).await,
        Ok(CoreBluetoothReply::Err(_))
    ));
    fixture.deliver_services(None).await;
    fixture
        .deliver_characteristics(&replacement_service, None)
        .await;
    let mut current_read = fixture.read(true);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*replacement));

    fixture.deliver_value(&old).await;
    assert_pending(
        &mut current_read,
        "late read callback from old characteristic",
    )
    .await;
    // Notifications use the same delegate method, even with no old waiter left to drain.
    fixture.deliver_value(&old).await;
    assert_pending(
        &mut current_read,
        "late notification from old characteristic",
    )
    .await;
    fixture.deliver_value(&replacement).await;
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, current_read).await,
        Ok(CoreBluetoothReply::ReadResult(bytes)) if bytes == [0xB2]
    ));
}

#[tokio::test]
async fn read_unique_characteristic_rejects_missing_failed_or_unreadable_discovery() {
    let mut fixture = UniqueReadFixture::new();
    let readable = characteristic(CBCharacteristicProperties::Read);
    let target = service(SERVICE_UUID, &[&readable]);
    fixture.set_native_services(&[&target]);
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&target, None).await;
    fixture.assert_rejected().await; // Native objects alone are not discovery evidence.

    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.assert_rejected().await; // Legacy map still has the old characteristic.
    fixture.deliver_characteristics(&target, None).await;
    let error = NSError::new(1, ns_string!("BtlePlugCoreBluetoothTests"));
    fixture.deliver_characteristics(&target, Some(&error)).await;
    assert!(
        fixture.internal.services[&SERVICE_UUID]
            .characteristics
            .contains_key(&CHARACTERISTIC_UUID)
    );
    fixture.assert_rejected().await;

    fixture.deliver_characteristics(&target, None).await;
    fixture.deliver_services(Some(&error)).await;
    fixture.assert_rejected().await;
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    let notify_only = characteristic(CBCharacteristicProperties::Notify);
    unsafe { target.setCharacteristics(Some(&NSArray::from_slice(&[&*notify_only]))) };
    fixture.deliver_characteristics(&target, None).await;
    fixture.assert_rejected().await;

    unsafe { target.setCharacteristics(None) };
    fixture.deliver_characteristics(&target, None).await;
    fixture.assert_rejected().await;
    *fixture.peripheral.ivars().services.lock().unwrap() = None;
    fixture.deliver_services(None).await;
    fixture.assert_rejected().await;
}

#[tokio::test]
async fn read_unique_characteristic_requires_noninvalidated_current_native_objects() {
    let mut fixture = UniqueReadFixture::new();
    let selected = characteristic(CBCharacteristicProperties::Read);
    let target = service(SERVICE_UUID, &[&selected]);
    let other_instance = service(
        SERVICE_UUID,
        &[&characteristic(CBCharacteristicProperties::Read)],
    );
    fixture.set_native_services(&[&target]);
    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&other_instance, None).await;
    fixture.assert_rejected().await;
    fixture.deliver_characteristics(&target, None).await;

    fixture.set_native_services(&[&target, &other_instance]);
    fixture.assert_rejected().await;
    fixture.set_native_services(&[&other_instance]);
    fixture.assert_rejected().await;
    fixture.set_native_services(&[&target]);
    fixture
        .peripheral
        .set_state(CBPeripheralState::Disconnecting);
    fixture.assert_rejected().await;
    fixture.peripheral.set_state(CBPeripheralState::Connected);

    let invalidated = NSArray::from_slice(&[&**target]);
    unsafe {
        fixture
            .delegate
            .peripheral_didModifyServices(&fixture.peripheral, &invalidated)
    };
    // The callback revokes evidence even before the event loop updates the legacy map.
    fixture.assert_rejected().await;
    assert!(matches!(
        fixture.event().await,
        CentralDelegateEvent::ServicesModified { .. }
    ));
    fixture.deliver_characteristics(&target, None).await; // A late callback cannot revive evidence.
    fixture.assert_rejected().await;

    fixture.request_discovery();
    fixture.deliver_services(None).await;
    fixture.deliver_characteristics(&target, None).await;
    let _read = fixture.read(true);
    let calls = fixture.take_native_reads();
    assert_eq!(calls.len(), 1);
    assert!(std::ptr::eq(&*calls[0], &*selected));
}
