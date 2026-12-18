// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Script} from "forge-std/Script.sol";
import {MirrorSwapper} from "../src/MirrorSwapper.sol";

contract DeployMirror is Script {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;

    function run() external {
        vm.startBroadcast();
        new MirrorSwapper(POOL_MANAGER);
        vm.stopBroadcast();
    }
}
