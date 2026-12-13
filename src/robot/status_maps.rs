pub(super) fn status_message(value: &str) -> Option<&'static str> {
    match value {
        "BR" => Some("Bonnet Removed"),
        "CCC" => Some("Clean Cycle Complete"),
        "CCP" => Some("Clean Cycle In Progress"),
        "CD" => Some("Cat Detected"),
        "CSF" => Some("Cat Sensor Fault"),
        "CSI" => Some("Cat Sensor Interrupted"),
        "CST" => Some("Cat Sensor Timing"),
        "DF1" => Some("Drawer Almost Full - 2 Cycles Left"),
        "DF2" => Some("Drawer Almost Full - 1 Cycle Left"),
        "DFS" => Some("Drawer Full"),
        "DHF" => Some("Dump + Home Position Fault"),
        "DPF" => Some("Dump Position Fault"),
        "EC" => Some("Empty Cycle"),
        "HPF" => Some("Home Position Fault"),
        "MOTOR_FAULT" => Some("Motor Fault"),
        "OFF" => Some("Off"),
        "OFFLINE" => Some("Offline"),
        "OTF" => Some("Over Torque Fault"),
        "P" => Some("Clean Cycle Paused"),
        "PD" => Some("Pinch Detect"),
        "PWRD" => Some("Powering Down"),
        "PWRU" => Some("Powering Up"),
        "RDY" => Some("Ready"),
        "SCF" => Some("Cat Sensor Fault At Startup"),
        "SDF" => Some("Drawer Full At Startup"),
        "SPF" => Some("Pinch Detect At Startup"),
        _ => None,
    }
}

pub(super) fn lr4_lr4_status(value: &str) -> Option<&'static str> {
    match value {
        "ROBOT_BONNET" => Some("BR"),
        "ROBOT_CAT_DETECT" => Some("CD"),
        "ROBOT_CAT_DETECT_DELAY" => Some("CST"),
        "ROBOT_CLEAN" => Some("CCP"),
        "ROBOT_EMPTY" => Some("EC"),
        "ROBOT_FIND_DUMP" => Some("CCP"),
        "ROBOT_IDLE" => Some("RDY"),
        "ROBOT_POWER_DOWN" => Some("PWRD"),
        "ROBOT_POWER_OFF" => Some("OFF"),
        "ROBOT_POWER_UP" => Some("PWRU"),
        _ => None,
    }
}

pub(super) fn lr4_activity_status(value: &str) -> Option<&'static str> {
    match value {
        "bonnetRemovedYes" => Some("BR"),
        "catDetectStuckLaser" => Some("CSF"),
        "catWeight" => Some("Pet Weight Recorded"),
        "DFIFullFlagOn" => Some("DFS"),
        "litterHopperDispensed" => Some("Litter Dispensed"),
        "odometerCleanCycles" => Some("Clean Cycles"),
        "powerTypeDC" => Some("Battery Backup"),
        "robotCycleStateCatDetect" => Some("CSI"),
        "robotCycleStatusDump" => Some("CCP"),
        "robotCycleStatusIdle" => Some("CCC"),
        "robotStatusCatDetect" => Some("CD"),
        _ => None,
    }
}

pub(super) fn lr4_cycle_state_status(value: &str) -> Option<&'static str> {
    match value {
        "CYCLE_STATE_CAT_DETECT" => Some("CSI"),
        "CYCLE_STATE_PAUSE" => Some("P"),
        _ => None,
    }
}

pub(super) fn lr4_display_code_status(value: &str) -> Option<&'static str> {
    match value {
        "DC_CAT_DETECT" => Some("CD"),
        _ => None,
    }
}

pub(super) fn lr4_fault_display_code_status(value: &str) -> Option<&'static str> {
    match value {
        "DC_CAT_DETECT_30M" => Some("CSF"),
        "DC_MTR_FAULT_OT_AMP" => Some("OTF"),
        "DC_MTR_FAULT_OT_SLP" => Some("OTF"),
        "DC_MTR_FAULT_PINCH" => Some("PD"),
        _ => None,
    }
}

pub(super) fn lr5_lr5_state(value: &str) -> Option<&'static str> {
    match value {
        "StRobotBonnet" => Some("BR"),
        "StRobotCatDetect" => Some("CD"),
        "StRobotCatDetectDelay" => Some("CST"),
        "StRobotClean" => Some("CCP"),
        "StRobotEmpty" => Some("EC"),
        "StRobotFindDump" => Some("CCP"),
        "StRobotIdle" => Some("RDY"),
        "StRobotPowerDown" => Some("PWRD"),
        "StRobotPowerOff" => Some("OFF"),
        "StRobotPowerUp" => Some("PWRU"),
        _ => None,
    }
}

pub(super) fn lr5_display_code_status(value: &str) -> Option<&'static str> {
    match value {
        "DcCatDetect" => Some("CD"),
        "DcDfiFull" => Some("DFS"),
        "DcModeCycle" => Some("CCP"),
        "DcModeIdle" => Some("RDY"),
        "DcxLampTest" => Some("PWRU"),
        "DcxSuspend" => Some("PWRD"),
        "DC_CAT_DETECT" => Some("CD"),
        _ => None,
    }
}

pub(super) fn lr5_status_indicator(value: &str) -> Option<&'static str> {
    match value {
        "READY" => Some("RDY"),
        "DRAWER_FULL" => Some("DFS"),
        "CYCLING" => Some("CCP"),
        "LITTER_LOW" => Some("RDY"),
        "CAT_DETECTED" => Some("CD"),
        "BONNET_REMOVED" => Some("BR"),
        "OFF" => Some("OFF"),
        "OFFLINE" => Some("OFFLINE"),
        _ => None,
    }
}

pub(super) fn lr5_cycle_state_status(value: &str) -> Option<&'static str> {
    match value {
        "StCatDetect" => Some("CSI"),
        "StPause" => Some("P"),
        "CYCLE_STATE_CAT_DETECT" => Some("CSI"),
        "CYCLE_STATE_PAUSE" => Some("P"),
        _ => None,
    }
}
