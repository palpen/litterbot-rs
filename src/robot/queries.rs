pub const LR4_MODEL: &str = r#"{
    unitId
    name
    serial
    userId
    espFirmware
    picFirmwareVersion
    picFirmwareVersionHex
    laserBoardFirmwareVersion
    laserBoardFirmwareVersionHex
    wifiRssi
    unitPowerType
    catWeight
    displayCode
    unitTimezone
    unitTime
    cleanCycleWaitTime
    isKeypadLockout
    nightLightMode
    nightLightBrightness
    isPanelSleepMode
    panelSleepTime
    panelWakeTime
    weekdaySleepModeEnabled {
        Sunday { sleepTime wakeTime isEnabled }
        Monday { sleepTime wakeTime isEnabled }
        Tuesday { sleepTime wakeTime isEnabled }
        Wednesday { sleepTime wakeTime isEnabled }
        Thursday { sleepTime wakeTime isEnabled }
        Friday { sleepTime wakeTime isEnabled }
        Saturday { sleepTime wakeTime isEnabled }
    }
    unitPowerStatus
    sleepStatus
    robotStatus
    globeMotorFaultStatus
    pinchStatus
    catDetect
    isBonnetRemoved
    isNightLightLEDOn
    odometerPowerCycles
    odometerCleanCycles
    panelBrightnessHigh
    panelBrightnessLow
    smartWeightEnabled
    odometerEmptyCycles
    odometerFilterCycles
    isDFIResetPending
    DFINumberOfCycles
    DFILevelPercent
    isDFIFull
    DFIFullCounter
    DFITriggerCount
    litterLevel
    DFILevelMM
    isCatDetectPending
    globeMotorRetractFaultStatus
    robotCycleStatus
    robotCycleState
    weightSensor
    isOnline
    isOnboarded
    isProvisioned
    isDebugModeActive
    lastSeen
    sessionId
    setupDateTime
    isFirmwareUpdateTriggered
    firmwareUpdateStatus
    wifiModeStatus
    isUSBPowerOn
    USBFaultStatus
    isDFIPartialFull
    isLaserDirty
    surfaceType
    hopperStatus
    scoopsSavedCount
    isHopperRemoved
    optimalLitterLevel
    litterLevelPercentage
    litterLevelState
}"#;

pub(super) const FEEDER_SET_MEAL_INSERT_SIZE: &str = r#"mutation UpdateFeederState($id: Int!, $state: jsonb) {
    update_feeder_unit_state_by_pk(pk_columns: {id: $id}, _append: {info: $state}) {
        info
        updated_at
    }
}"#;

pub(super) const FEEDER_SET_NAME: &str = r#"mutation UpdateFeeder($id: Int!, $name: String!) {
    update_feeder_unit_by_pk(pk_columns: {id: $id}, _set: {name: $name}) {
        name
    }
}"#;

pub(super) const LR4_DISPATCH_COMMAND: &str = r#"mutation sendCommand(
        $serial: String!
        $command: String!
        $value: String
        $commandSource: String
    ) {
    sendLitterRobot4Command(
        input: {
        serial: $serial
        command: $command
        value: $value
        commandSource: $commandSource
        }
    )
}"#;

pub(super) const LR4_SET_NAME: &str = r#"mutation rename(
    $serial: String!
    $name: String
) {
    updateLitterRobot4(
        input: {
            serial: $serial
            name: $name
        }
    ) {
        name
    }
}"#;

pub(super) const LR4_GET_ACTIVITY_HISTORY: &str = r#"query GetLR4Activity(
    $serial: String!
    $startTimestamp: String
    $endTimestamp: String
    $limit: Int
    $consumer: String
) {
    getLitterRobot4Activity(
        serial: $serial
        startTimestamp: $startTimestamp
        endTimestamp: $endTimestamp
        limit: $limit
        consumer: $consumer
    ) {
        serial
        measure
        timestamp
        value
        actionValue
        originalHex
        valueString
        stateString
        consumer
        commandSource
    }
}"#;

pub(super) const LR4_GET_INSIGHT: &str = r#"query GetLR4Insights(
    $serial: String!
    $startTimestamp: String
    $timezoneOffset: Int
) {
    getLitterRobot4Insights(
        serial: $serial
        startTimestamp: $startTimestamp
        timezoneOffset: $timezoneOffset
    ) {
        totalCycles
        averageCycles
        cycleHistory {
            date
            numberOfCycles
        }
        totalCatDetections
    }
}"#;

pub(super) const LR4_GET_FIRMWARE_DETAILS: &str = r#"query getFirmwareDetails($serial: String!) {
    litterRobot4CompareFirmwareVersion(serial: $serial) {
        isEspFirmwareUpdateNeeded
        isPicFirmwareUpdateNeeded
        isLaserboardFirmwareUpdateNeeded
        latestFirmware {
            espFirmwareVersion
            picFirmwareVersion
            laserBoardFirmwareVersion
        }
    }
}"#;

pub(super) const LR4_UPDATE_FIRMWARE: &str = r#"mutation updateFirmware($serial: String!) {
    litterRobot4TriggerFirmwareUpdate(input: {serial: $serial}) {
        isUpdateTriggered
        isEspFirmwareUpdateNeeded
        isPicFirmwareUpdateNeeded
        isLaserboardFirmwareUpdateNeeded
    }
}"#;

pub(super) const LR4_TOGGLE_HOPPER: &str = r#"mutation ToggleHopper($serial: String!, $isRemoved: Boolean!) {
    toggleHopper(serial: $serial, isRemoved: $isRemoved) {
        success
    }
}"#;
