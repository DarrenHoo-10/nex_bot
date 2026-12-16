import XCTest
import SwiftUI
import NexClientKit
@testable import NexRenderFixture

final class AvatarRenderingTests: XCTestCase {
    @MainActor func testPlushArtAndPoses() throws {
        for layer in ["blue-eyes", "green-eyes", "enter-light"] {
            XCTAssertNotNil(PlushArtwork.image(layer, small: false), layer)
        }
        for avatar in PlushAvatar.allCases {
            let id = avatar.rawValue
            let bot = Bot(row: ["id": "b", "appearance_json": .string("{\"kind\":\"plush\",\"id\":\"\(id)\"}")])
            XCTAssertEqual(AgentAppearance.of(bot, firstID: "b"), .plush(avatar))
            XCTAssertNotNil(PlushArtwork.image(id, small: false), id)
            XCTAssertNotNil(PlushArtwork.image(id, small: true), id)
            for state in CompanionState.allCases {
                let content = HStack {
                    AgentAvatar(appearance: .plush(avatar), state: state, size: 40)
                    PlushAvatarBody(avatar: avatar, state: state, size: 184, animated: false, onKey: true)
                }
                let renderer = ImageRenderer(content: content)
                let cgImage = try XCTUnwrap(renderer.cgImage, "\(id):\(state)")
                let pixels = try XCTUnwrap(cgImage.dataProvider?.data) as Data
                XCTAssertGreaterThan(Set(pixels).count, 100, "Missing artwork: \(id)")
                if state == .idle || state == .thinking {
                    #if os(macOS)
                    let image = try XCTUnwrap(renderer.nsImage)
                    #else
                    let image = try XCTUnwrap(renderer.uiImage)
                    #endif
                    let attachment = XCTAttachment(image: image)
                    attachment.name = "plush-\(id)-\(state.rawValue)"; attachment.lifetime = .keepAlways; add(attachment)
                }
            }
        }
        let waiting = AgentTask(row: ["id": "t", "bot_id": "b", "status": "needs_reconciliation"])
        XCTAssertEqual(CompanionState(task: waiting), .approval)
    }

    func testCustomAvatarSurvivesAndOldSnapshotsUsePlushDefaults() {
        let custom = Bot(row: ["id": "b", "appearance_json": "{\"kind\":\"custom\",\"id\":\"avatar_12345678\"}"])
        XCTAssertEqual(AgentAppearance.of(custom, firstID: "b"), .custom("avatar_12345678"))
        let old = Bot(row: ["id": "b", "appearance_json": "{\"kind\":\"portrait\",\"id\":\"fox\"}"])
        XCTAssertEqual(AgentAppearance.of(old, firstID: "b"), .plush(.blue))
        XCTAssertEqual(AgentAppearance.of(Bot(row: ["id": "c"]), firstID: "b"), .plush(.iris))
    }

    func testMotionResolvesAndShrinksInLists() {
        let jump = PlushMotion.sample(state: .done, elapsed: 0.4, small: false)
        XCTAssertGreaterThan(jump.lift, PlushMotion.sample(state: .done, elapsed: 0.4, small: true).lift)
        XCTAssertEqual(PlushMotion.sample(state: .done, elapsed: 1, small: false), .init())
        XCTAssertGreaterThan(PlushMotion.sample(state: .working, elapsed: 0.25, small: false).press, 0)
        XCTAssertLessThan(PlushMotion.sample(state: .thinking, elapsed: 0.25, small: false).gazeY, 0)
    }

    @MainActor func testBundledArtworkRendersInBothThemesAndNarrowPicker() throws {
        for dark in [false, true] {
            let content = RoleAvatarOptions(choice: .constant(.plush(.iris)))
                .padding(16).frame(width: 375)
                .background { WorkspaceSurface(kind: .reading) }
                .environment(\.colorScheme, dark ? .dark : .light)
            let renderer = ImageRenderer(content: content)
            renderer.scale = 2
            #if os(macOS)
            let image = try XCTUnwrap(renderer.nsImage)
            #else
            let image = try XCTUnwrap(renderer.uiImage)
            #endif
            XCTAssertEqual(image.size.width, 375, accuracy: 0.1)
            let attachment = XCTAttachment(image: image)
            attachment.name = "role-picker-\(dark ? "dark" : "light")"
            attachment.lifetime = .keepAlways
            add(attachment)
        }
    }
}
