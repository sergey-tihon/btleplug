use super::*;

async fn discover(
    internal: &mut PeripheralInternal,
    delegate: &CentralDelegate,
    events: &mut Receiver<CentralDelegateEvent>,
    peripheral: &TestPeripheral,
    services: &[Retained<CBService>],
) {
    let discovery =
        discover_characteristics(internal, delegate, events, peripheral, services).await;
    let (&service_uuid, service) = internal.services.iter().next().unwrap();
    if service.characteristics.contains_key(&BATTERY_LEVEL) {
        internal.set_characteristic_descriptors(service_uuid, BATTERY_LEVEL, HashMap::new(), false);
    }
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, discovery).await,
        Ok(CoreBluetoothReply::ServicesDiscovered(..))
    ));
}

async fn discover_characteristics(
    internal: &mut PeripheralInternal,
    delegate: &CentralDelegate,
    events: &mut Receiver<CentralDelegateEvent>,
    peripheral: &TestPeripheral,
    services: &[Retained<CBService>],
) -> CoreBluetoothReplyFuture {
    *peripheral.ivars().services.lock().unwrap() = Some(NSArray::from_retained_slice(services));
    let discovery = CoreBluetoothReplyFuture::default();
    internal.discover_services(delegate, discovery.get_state_clone());
    unsafe { delegate.peripheral_didDiscoverServices(peripheral, None) };
    let Some(CentralDelegateEvent::DiscoveredServices {
        services: flattened,
        error,
        ..
    }) = tokio::time::timeout(CALLBACK_TIMEOUT, events.next())
        .await
        .unwrap()
    else {
        panic!("missing services event");
    };
    assert_eq!(flattened.len(), 1);
    internal.set_discovered_services(flattened, error);
    for service in services {
        unsafe {
            delegate
                .peripheral_didDiscoverCharacteristicsForService_error(peripheral, service, None)
        };
        let Some(CentralDelegateEvent::DiscoveredCharacteristics {
            service_uuid,
            characteristics,
            error,
            ..
        }) = tokio::time::timeout(CALLBACK_TIMEOUT, events.next())
            .await
            .unwrap()
        else {
            panic!("missing characteristics event");
        };
        internal.set_characteristics(service_uuid, characteristics, error);
    }
    discovery
}

fn read_battery(
    internal: &mut PeripheralInternal,
    delegate: &CentralDelegate,
) -> CoreBluetoothReplyFuture {
    let read = CoreBluetoothReplyFuture::default();
    internal.read_value(
        delegate,
        CharacteristicReadTarget::SystemBattery,
        read.get_state_clone(),
    );
    read
}

async fn deliver_value(fixture: &mut NotificationFixture, value: u8) {
    let characteristic = fixture.characteristics[0].characteristic.clone();
    deliver_value_from(fixture, &characteristic, value).await;
}

async fn deliver_value_from(
    fixture: &mut NotificationFixture,
    characteristic: &CBMutableCharacteristic,
    value: u8,
) {
    unsafe {
        characteristic.setValue(Some(&NSData::from_vec(vec![value])));
        fixture
            .delegate
            .peripheral_didUpdateValueForCharacteristic_error(
                &fixture.peripheral,
                characteristic,
                None,
            );
    }
    let Some(CentralDelegateEvent::CharacteristicNotified(update)) =
        tokio::time::timeout(CALLBACK_TIMEOUT, fixture.delegate_receiver.next())
            .await
            .unwrap()
    else {
        panic!("missing battery value event");
    };
    assert_eq!(update.peripheral_uuid, fixture.peripheral_uuid);
    fixture
        .internal
        .on_characteristic_read(&fixture.delegate, update)
        .await;
}

#[tokio::test]
async fn read_system_battery_requires_completed_descriptor_discovery_before_dispatch() {
    let mut fixture = NotificationFixture::new(&[BATTERY_LEVEL]);
    fixture.peripheral.set_state(CBPeripheralState::Connected);
    let service = fixture.internal.services[&BATTERY_SERVICE]
        .cbservice
        .clone();
    let mut discovery = discover_characteristics(
        &mut fixture.internal,
        &fixture.delegate,
        &mut fixture.delegate_receiver,
        &fixture.peripheral,
        &[service],
    )
    .await;
    assert_pending(&mut discovery, "descriptors not discovered yet").await;

    let read = read_battery(&mut fixture.internal, &fixture.delegate);
    let native_reads = &fixture.peripheral.ivars().read_value_calls;
    assert!(native_reads.lock().unwrap().is_empty());
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, read).await,
        Ok(CoreBluetoothReply::Err(_))
    ));

    let unique_read = CoreBluetoothReplyFuture::default();
    fixture.internal.read_value(
        &fixture.delegate,
        CharacteristicReadTarget::Unique(BATTERY_SERVICE, BATTERY_LEVEL),
        unique_read.get_state_clone(),
    );
    assert_eq!(native_reads.lock().unwrap().len(), 1);
    deliver_value(&mut fixture, 98).await;
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, unique_read).await,
        Ok(CoreBluetoothReply::ReadResult(bytes)) if bytes == [98]
    ));

    fixture.internal.set_characteristic_descriptors(
        BATTERY_SERVICE,
        BATTERY_LEVEL,
        HashMap::new(),
        false,
    );
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, discovery).await,
        Ok(CoreBluetoothReply::ServicesDiscovered(..))
    ));
    let read = read_battery(&mut fixture.internal, &fixture.delegate);
    assert_eq!(
        fixture
            .peripheral
            .ivars()
            .read_value_calls
            .lock()
            .unwrap()
            .len(),
        2
    );
    deliver_value(&mut fixture, 97).await;
    assert!(matches!(
        tokio::time::timeout(CALLBACK_TIMEOUT, read).await,
        Ok(CoreBluetoothReply::BatterySample(1, bytes)) if bytes == [97]
    ));
}

#[tokio::test]
async fn managed_battery_values_are_ordered_and_release_only_managed_interest() {
    let mut fixture = NotificationFixture::new(&[BATTERY_LEVEL]);
    fixture.peripheral.set_state(CBPeripheralState::Connected);
    let service = fixture.internal.services[&BATTERY_SERVICE]
        .cbservice
        .clone();
    discover(
        &mut fixture.internal,
        &fixture.delegate,
        &mut fixture.delegate_receiver,
        &fixture.peripheral,
        &[service],
    )
    .await;
    fixture.characteristics[0]
        .characteristic
        .ivars()
        .store(true, Ordering::SeqCst);
    let (events, mut samples) = tokio::sync::mpsc::channel(4);
    let borrowed = CoreBluetoothReplyFuture::default();
    fixture.internal.start_battery_interest(
        &fixture.delegate,
        1,
        events.clone(),
        borrowed.get_state_clone(),
    );
    assert!(matches!(borrowed.await, CoreBluetoothReply::Err(_)));
    assert!(fixture.set_notify_calls().is_empty());

    fixture.characteristics[0]
        .characteristic
        .ivars()
        .store(false, Ordering::SeqCst);
    let setup = CoreBluetoothReplyFuture::default();
    fixture
        .internal
        .start_battery_interest(&fixture.delegate, 2, events, setup.get_state_clone());
    deliver_notification_state_callback(&mut fixture, 0, None, "battery enable").await;
    assert!(matches!(setup.await, CoreBluetoothReply::Ok));
    deliver_value(&mut fixture, 99).await;
    let read = read_battery(&mut fixture.internal, &fixture.delegate);
    deliver_value(&mut fixture, 98).await;
    deliver_value(&mut fixture, 97).await;
    assert!(matches!(read.await, CoreBluetoothReply::BatterySample(2, bytes) if bytes == [98]));
    assert_eq!(samples.try_recv().unwrap(), (1, vec![99]));
    assert_eq!(samples.try_recv().unwrap(), (3, vec![97]));
    drop(read_battery(&mut fixture.internal, &fixture.delegate));
    deliver_value(&mut fixture, 96).await;
    assert_eq!(samples.try_recv().unwrap(), (4, vec![96]));

    let unrelated = CoreBluetoothReplyFuture::default();
    fixture
        .internal
        .stop_battery_interest(1, unrelated.get_state_clone());
    assert!(matches!(unrelated.await, CoreBluetoothReply::Ok));
    assert_eq!(fixture.set_notify_calls().len(), 1);
    let stop = CoreBluetoothReplyFuture::default();
    fixture
        .internal
        .stop_battery_interest(2, stop.get_state_clone());
    deliver_value(&mut fixture, 96).await;
    assert!(
        tokio::time::timeout(CALLBACK_TIMEOUT, samples.recv())
            .await
            .unwrap()
            .is_none()
    );
    deliver_notification_state_callback(&mut fixture, 0, None, "battery disable").await;
    assert!(matches!(stop.await, CoreBluetoothReply::Ok));
    assert!(fixture.internal.battery_interest.is_none());

    let read_only = read_battery(&mut fixture.internal, &fixture.delegate);
    deliver_value(&mut fixture, 95).await;
    assert!(
        matches!(read_only.await, CoreBluetoothReply::BatterySample(6, bytes) if bytes == [95])
    );
    assert_eq!(
        fixture.set_notify_calls(),
        [
            RecordedSetNotify {
                characteristic_uuid: BATTERY_LEVEL,
                enabled: true
            },
            RecordedSetNotify {
                characteristic_uuid: BATTERY_LEVEL,
                enabled: false
            },
        ]
    );
}

#[tokio::test]
async fn managed_battery_ignores_replaced_native_value_callback() {
    let mut fixture = NotificationFixture::new(&[BATTERY_LEVEL]);
    fixture.peripheral.set_state(CBPeripheralState::Connected);
    let old_service = fixture.internal.services[&BATTERY_SERVICE]
        .cbservice
        .clone();
    discover(
        &mut fixture.internal,
        &fixture.delegate,
        &mut fixture.delegate_receiver,
        &fixture.peripheral,
        std::slice::from_ref(&old_service),
    )
    .await;
    let current = TestCharacteristic::new(
        &uuid_to_cbuuid(BATTERY_LEVEL),
        CBCharacteristicProperties::Read | CBCharacteristicProperties::Notify,
    );
    let service = unsafe {
        CBMutableService::initWithType_primary(
            CBMutableService::alloc(),
            &uuid_to_cbuuid(BATTERY_SERVICE),
            true,
        )
    };
    let level: &CBCharacteristic = &current;
    unsafe { service.setCharacteristics(Some(&NSArray::from_slice(&[level]))) };
    let old = std::mem::replace(&mut fixture.characteristics[0].characteristic, current);
    discover(
        &mut fixture.internal,
        &fixture.delegate,
        &mut fixture.delegate_receiver,
        &fixture.peripheral,
        &[Retained::into_super(service)],
    )
    .await;

    let (events, mut samples) = tokio::sync::mpsc::channel(2);
    let setup = CoreBluetoothReplyFuture::default();
    fixture
        .internal
        .start_battery_interest(&fixture.delegate, 1, events, setup.get_state_clone());
    deliver_notification_state_callback(&mut fixture, 0, None, "replacement battery enable").await;
    assert!(matches!(setup.await, CoreBluetoothReply::Ok));

    deliver_value_from(&mut fixture, &old, 99).await;
    assert!(matches!(
        samples.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    deliver_value(&mut fixture, 98).await;
    assert_eq!(samples.try_recv().unwrap(), (1, vec![98]));
}

#[tokio::test]
async fn battery_native_callbacks_do_not_hide_duplicate_instances() {
    for (services_count, levels_count, readable, service_uuid) in [
        (1, 1, true, BATTERY_SERVICE),
        (2, 1, true, BATTERY_SERVICE),
        (1, 2, true, BATTERY_SERVICE),
        (1, 0, true, BATTERY_SERVICE),
        (1, 1, false, BATTERY_SERVICE),
        (1, 1, true, Uuid::from_u128(3)),
    ] {
        let (peripheral, mut internal) = new_test_internal(Uuid::from_u128(2));
        std::mem::forget(peripheral.clone());
        peripheral.set_state(CBPeripheralState::Connected);
        let services: Vec<Retained<CBService>> = (0..services_count)
            .map(|_| {
                let service = unsafe {
                    CBMutableService::initWithType_primary(
                        CBMutableService::alloc(),
                        &uuid_to_cbuuid(service_uuid),
                        true,
                    )
                };
                let levels: Vec<Retained<CBCharacteristic>> = (0..levels_count)
                    .map(|_| unsafe {
                        Retained::into_super(
                            CBMutableCharacteristic::initWithType_properties_value_permissions(
                                CBMutableCharacteristic::alloc(),
                                &uuid_to_cbuuid(BATTERY_LEVEL),
                                CBCharacteristicProperties::Notify
                                    | if readable {
                                        CBCharacteristicProperties::Read
                                    } else {
                                        CBCharacteristicProperties::empty()
                                    },
                                None,
                                CBAttributePermissions::Readable,
                            ),
                        )
                    })
                    .collect();
                unsafe { service.setCharacteristics(Some(&NSArray::from_retained_slice(&levels))) };
                Retained::into_super(service)
            })
            .collect();
        let (sender, mut events) = mpsc::channel(2);
        let delegate = CentralDelegate::new(sender);
        discover(
            &mut internal,
            &delegate,
            &mut events,
            &peripheral,
            &services,
        )
        .await;

        let qualified =
            services_count == 1 && levels_count == 1 && readable && service_uuid == BATTERY_SERVICE;
        let mut read = read_battery(&mut internal, &delegate);
        assert_eq!(
            peripheral.ivars().read_value_calls.lock().unwrap().len(),
            usize::from(qualified)
        );
        if qualified {
            assert_pending(&mut read, "qualified read awaits its callback").await;
        } else {
            assert!(matches!(read.await, CoreBluetoothReply::Err(_)));
            assert_interest_rejected(&mut internal, &delegate).await;
            assert!(peripheral.set_notify_calls().is_empty());
        }
        delegate.invalidate_discovery(&peripheral);
        assert!(matches!(
            read_battery(&mut internal, &delegate).await,
            CoreBluetoothReply::Err(_)
        ));
        assert_interest_rejected(&mut internal, &delegate).await;
    }
}

async fn assert_interest_rejected(internal: &mut PeripheralInternal, delegate: &CentralDelegate) {
    let (events, _receiver) = tokio::sync::mpsc::channel(1);
    let subscribe = CoreBluetoothReplyFuture::default();
    internal.start_battery_interest(delegate, 1, events, subscribe.get_state_clone());
    assert!(matches!(subscribe.await, CoreBluetoothReply::Err(_)));
}
