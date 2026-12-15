import Foundation
import Testing

@Test func privacyManifestIsBundledAndDeclaresOnlyUsedRequiredReasonAPIs() throws {
    let iosDirectory = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
    let manifest = iosDirectory.appendingPathComponent("PeppyMobile/PrivacyInfo.xcprivacy")
    let project = try String(contentsOf: iosDirectory.appendingPathComponent("PeppyMobile.xcodeproj/project.pbxproj"))
    let data = try Data(contentsOf: manifest)
    let values = try #require(
        try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
    )
    let accessed = try #require(values["NSPrivacyAccessedAPITypes"] as? [[String: Any]])
    let reasons = Dictionary(uniqueKeysWithValues: try accessed.map { entry in
        let category = try #require(entry["NSPrivacyAccessedAPIType"] as? String)
        let values = try #require(entry["NSPrivacyAccessedAPITypeReasons"] as? [String])
        return (category, Set(values))
    })

    let collected = try #require(values["NSPrivacyCollectedDataTypes"] as? [[String: Any]])
    let collectedEntries = try collected.map { entry in
        CollectedDataEntry(
            type: try #require(entry["NSPrivacyCollectedDataType"] as? String),
            linked: entry["NSPrivacyCollectedDataTypeLinked"] as? Bool,
            tracking: entry["NSPrivacyCollectedDataTypeTracking"] as? Bool,
            purposes: try #require(entry["NSPrivacyCollectedDataTypePurposes"] as? [String])
        )
    }

    #expect(values["NSPrivacyTracking"] as? Bool == false)
    #expect(collectedEntries == [
        CollectedDataEntry(
            type: "NSPrivacyCollectedDataTypeOtherDiagnosticData",
            linked: false,
            tracking: false,
            purposes: ["NSPrivacyCollectedDataTypePurposeAppFunctionality"]
        ),
        CollectedDataEntry(
            type: "NSPrivacyCollectedDataTypePerformanceData",
            linked: false,
            tracking: false,
            purposes: ["NSPrivacyCollectedDataTypePurposeAppFunctionality"]
        ),
    ])
    #expect(reasons == [
        "NSPrivacyAccessedAPICategoryDiskSpace": ["E174.1"],
        "NSPrivacyAccessedAPICategoryFileTimestamp": ["C617.1"],
        "NSPrivacyAccessedAPICategorySystemBootTime": ["35F9.1"],
        "NSPrivacyAccessedAPICategoryUserDefaults": ["CA92.1"],
    ])
    #expect(project.contains("PrivacyInfo.xcprivacy in Resources"))
}

private struct CollectedDataEntry: Equatable {
    let type: String
    let linked: Bool?
    let tracking: Bool?
    let purposes: [String]
}
