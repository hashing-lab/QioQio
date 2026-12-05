// qioqio-platform/resources/scproxy.swift
//
// Read-only SystemConfiguration snapshot helper.
//
// It reads the effective proxy dictionary (SCDynamicStoreCopyProxies) and the
// persisted per-service proxy protocol configuration (SCPreferences /
// SCNetworkService). It never writes configuration — writes go through
// `networksetup` and are orchestrated by Rust (qioqio-platform), which owns
// the transaction / journal / CAS semantics.
//
// JSON I/O 语义与 archive/python-legacy/tools/scproxy.swift 保持一致
// （snapshot/active/version 三个子命令、sortedKeys、ISO8601 capturedAt）。
//
// Build (explicit only — the default product path never compiles or runs this):
//   swiftc -O resources/scproxy.swift -o <runtime>/bin/scproxy \
//     -framework SystemConfiguration -framework Foundation

import Foundation
import SystemConfiguration

func jsonSafe(_ value: Any) -> Any {
    if let dict = value as? [String: Any] {
        var out: [String: Any] = [:]
        for (key, item) in dict {
            out[key] = jsonSafe(item)
        }
        return out
    }
    if let dict = value as? NSDictionary {
        var out: [String: Any] = [:]
        for (key, item) in dict {
            out[String(describing: key)] = jsonSafe(item)
        }
        return out
    }
    if let array = value as? [Any] {
        return array.map { jsonSafe($0) }
    }
    if let array = value as? NSArray {
        return array.map { jsonSafe($0) }
    }
    if let string = value as? String { return string }
    if let number = value as? NSNumber { return number }
    if let data = value as? Data { return data.base64EncodedString() }
    if value is NSNull { return NSNull() }
    return String(describing: value)
}

func activeProxies() -> [String: Any] {
    guard let store = SCDynamicStoreCreate(nil, "qioqio-scproxy" as CFString, nil, nil),
          let proxies = SCDynamicStoreCopyProxies(store) else {
        return [:]
    }
    return jsonSafe(proxies) as? [String: Any] ?? [:]
}

func serviceSnapshots() -> [[String: Any]] {
    guard let prefs = SCPreferencesCreate(nil, "qioqio-scproxy" as CFString, nil),
          let services = SCNetworkServiceCopyAll(prefs) as? [SCNetworkService] else {
        return []
    }
    var out: [[String: Any]] = []
    for service in services {
        var item: [String: Any] = [:]
        item["name"] = SCNetworkServiceGetName(service) as String? ?? ""
        item["serviceId"] = SCNetworkServiceGetServiceID(service) as String? ?? ""
        item["enabled"] = SCNetworkServiceGetEnabled(service)
        if let interface = SCNetworkServiceGetInterface(service),
           let bsd = SCNetworkInterfaceGetBSDName(interface) {
            item["device"] = bsd as String
        }
        if let protocolRef = SCNetworkServiceCopyProtocol(service, kSCNetworkProtocolTypeProxies) {
            item["protocolEnabled"] = SCNetworkProtocolGetEnabled(protocolRef)
            if let config = SCNetworkProtocolGetConfiguration(protocolRef) {
                item["config"] = jsonSafe(config)
            } else {
                item["config"] = [:]
            }
        } else {
            item["config"] = [:]
        }
        out.append(item)
    }
    return out
}

let command = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "snapshot"
switch command {
case "active":
    let payload: [String: Any] = ["active": activeProxies()]
    let data = try! JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
    print(String(data: data, encoding: .utf8)!)
case "snapshot":
    let payload: [String: Any] = [
        "capturedAt": ISO8601DateFormatter().string(from: Date()),
        "active": activeProxies(),
        "services": serviceSnapshots(),
    ]
    let data = try! JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
    print(String(data: data, encoding: .utf8)!)
case "version":
    print("qioqio-scproxy 1")
default:
    FileHandle.standardError.write("usage: scproxy [snapshot|active|version]\n".data(using: .utf8)!)
    exit(2)
}
