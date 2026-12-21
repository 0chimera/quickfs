import XCTest

/// Uses the app like a person would, while `test.sh` runs QuickFS on the Mac.
/// Each test goes on where the one before it ended.
final class ExchangeTests: XCTestCase {
    private let app = XCUIApplication()
    private let folder = URL(fileURLWithPath: ProcessInfo.processInfo.environment["WORK"] ?? "/")
    private static var count = 0
    private static var id = ""
    private var id: String { Self.id }

    override func setUp() {
        // The other tests still run.
        continueAfterFailure = false
    }

    override func tearDown() {
        app.terminate()
    }

    func test1Starting() throws {
        app.launch()
        // Whether QuickFS may find devices. Simulators don't always ask.
        let allow = XCUIApplication(bundleIdentifier: "com.apple.springboard").buttons["Allow"]
        if allow.waitForExistence(timeout: 3) {
            show("permission")
            allow.tap()
        }
        see(app.staticTexts["Looking for devices"])
        show("start")
        let own = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "This iPhone's ID")).firstMatch
        Self.id = try XCTUnwrap(own.label.split(separator: " ").last.map(String.init))
    }

    func test2Adding() {
        app.launch()
        // The iPhone adds the Mac, which lets it in.
        mac("quickfs allow \(id); start_mac")
        tap(app.buttons["MacBook"], within: 30)
        see(app.staticTexts["Added MacBook"], within: 20)
        see(app.staticTexts["Send to MacBook"])
        show("added")

        // The Mac adds the iPhone, and has to ask.
        mac("quickfs add \(id)", waiting: false)
        see(app.buttons["Yes"], within: 30)
        show("question")
        tap(app.buttons["Yes"])
        see(app.staticTexts["MacBook can now send you files"])
    }

    func test3Receiving() {
        start()
        mac("quickfs send \(id) picture.png")
        see(app.staticTexts["picture.png from MacBook"])
        tap(app.buttons["Show"])
        tap(app.staticTexts["picture.png"])
        see(app.otherElements["QLPreviewControllerView"])
        Thread.sleep(forTimeInterval: 3)
        show("preview")

        start()
        mac("quickfs send \(id) big.bin", waiting: false)
        see(app.staticTexts["Receiving from MacBook"], within: 20)
        show("receiving")
        see(app.staticTexts["big.bin from MacBook"], within: 90)
        tap(app.buttons["Received files"])
        see(app.staticTexts["big.bin"])
        show("received")
    }

    func test4SendingPhotos() {
        start()
        tap(app.buttons["Photos"])
        let photo = app.images.matching(NSPredicate(format: "label BEGINSWITH 'Photo, '")).firstMatch
        see(photo, within: 30)
        show("photos", withDetails: true)
        tap(photo)
        tap(app.navigationBars["Photos"].buttons["Done"])
        see(app.staticTexts["Sent to MacBook"], within: 30)
        show("sent")
        let received = mac("ls received")
        XCTAssertTrue(received.contains("IMG_"), received)
    }

    func test5SendingFiles() {
        start()
        tap(app.buttons["Files"])
        let file = app.cells.matching(NSPredicate(format: "label BEGINSWITH 'big'")).firstMatch
        if !file.waitForExistence(timeout: 5) {
            show("files", withDetails: true)
            for name in ["Browse", "On My iPhone", "QuickFS"] {
                let step = app.descendants(matching: .any).matching(identifier: name).firstMatch
                if step.waitForExistence(timeout: 3) { tap(step) }
            }
        }
        see(file)
        show("files", withDetails: true)
        tap(file)
        let open = app.buttons["Open"]
        tap(open.waitForExistence(timeout: 2) ? open : app.navigationBars.buttons["Done"].firstMatch)
        see(app.progressIndicators["Progress"], or: app.otherElements["Progress"], within: 20)
        show("sending", withDetails: true)
        see(app.staticTexts["Sent to MacBook"], within: 60)
        XCTAssertEqual(mac("cmp big.bin received/big.bin && echo same"), "same\n")
    }

    func test6OpeningFromAnotherApp() {
        start()
        // Pictures would open in an app that comes with iOS.
        mac("quickfs send \(id) sample.dat")
        see(app.staticTexts["sample.dat from MacBook"])
        mac("""
            app=$(xcrun simctl get_app_container booted app.quickfs.ios data)
            xcrun simctl openurl booted "file://$app/Documents/sample.dat"
            """)
        see(app.staticTexts["Send sample.dat?"])
        show("open")
        tap(app.buttons["Send"])
        see(app.staticTexts["Sent to MacBook"], within: 30)
        XCTAssertTrue(mac("ls received").contains("sample.dat"))
    }

    /// The Mac also runs a server, which the iPhone starts to use.
    func test7UsingServer() {
        start()
        mac("server register \(id); start_server")
        tap(app.buttons["Settings"])
        let name = app.textFields["Name"]
        tap(name)
        type(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 40) + "My phone\n", into: name)
        let server = app.textFields["None"]
        tap(server)
        type("127.0.0.1:47832\n", into: server)
        let connected = NSPredicate(format: "label ENDSWITH 'Connected to Server'")
        see(app.staticTexts.matching(connected).firstMatch, within: 20)
        show("settings", withDetails: true)
        tap(app.buttons["Done"])
        see(app.staticTexts["My phone"])
        see(app.staticTexts["Server"])
        show("server")
        tap(app.buttons["Network"])
        see(app.staticTexts["Connected through your server"])
        show("network")
        tap(app.buttons["Done"])
    }

    private var isOnline: String { "quickfs list | grep \(id) | grep -q online" }

    /// Once iOS stops the app, the server keeps files until it's open again.
    func test8Sleeping() {
        start()
        mac("until \(isOnline); do sleep 0.5; done")
        XCUIDevice.shared.press(.home)
        mac("while \(isOnline); do sleep 1; done")
        let sent = mac("quickfs send \(id) later.txt; quickfs list")
        XCTAssertTrue(sent.contains("pending"), sent)
        app.activate()
        see(app.staticTexts["later.txt from MacBook"], within: 20)
        let list = mac("quickfs list")
        XCTAssertTrue(list.contains("My phone"), list)
        show("awake")
    }

    func test9Looks() {
        mac("start_others")
        start()
        see(app.buttons["Device 9"])
        show("many")
        app.buttons["Device 3"].swipeUp()
        let last = app.buttons["Device 9"]
        XCTAssertTrue(last.isHittable)
        show("many-end")
        mac("xcrun simctl ui booted appearance dark")
        show("dark")
        tap(app.buttons["Network"])
        show("dark-network")
        tap(app.buttons["Done"])
        tap(app.buttons["Settings"])
        show("dark-settings")
    }

    // MARK: Helpers

    private func see(_ element: XCUIElement, or other: XCUIElement? = nil, within seconds: Double = 10) {
        let end = Date(timeIntervalSinceNow: seconds)
        while Date() < end {
            if element.exists || other?.exists == true { return }
            Thread.sleep(forTimeInterval: 0.2)
        }
        // Whatever is there instead is the best explanation.
        show("missing", withDetails: true)
        XCTFail("This never showed up: \(element)")
    }

    /// Starts the app again, whatever it was doing, with a device to send to.
    private func start() {
        app.launch()
        see(app.staticTexts["Send to MacBook"])
    }

    private func type(_ text: String, into field: XCUIElement) {
        if field.exists { field.typeText(text) }
    }

    private func tap(_ element: XCUIElement, within seconds: Double = 10) {
        see(element, within: seconds)
        guard element.exists else { return }
        if element.isHittable {
            element.tap()
        } else {
            // The system's pickers belong to another process.
            element.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        }
    }

    private func show(_ name: String, withDetails: Bool = false) {
        // Lets animations end.
        Thread.sleep(forTimeInterval: 0.7)
        Self.count += 1
        let file = folder.appendingPathComponent(String(format: "shots/%02d-%@", Self.count, name))
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: file.appendingPathExtension("png"))
        if withDetails {
            try? app.debugDescription.write(
                to: file.appendingPathExtension("txt"), atomically: true, encoding: .utf8)
        }
    }

    /// Runs something on the Mac, and returns what it printed.
    @discardableResult
    private func mac(_ command: String, waiting: Bool = true) -> String {
        Self.count += 1
        let task = folder.appendingPathComponent("tasks/\(Self.count)")
        try? command.write(to: task.appendingPathExtension("sh"), atomically: true, encoding: .utf8)
        guard waiting else { return "" }
        let done = task.appendingPathExtension("done")
        for _ in 0..<600 {
            if let output = try? String(contentsOf: done, encoding: .utf8) { return output }
            Thread.sleep(forTimeInterval: 0.1)
        }
        XCTFail("This never ended on the Mac: \(command)")
        return ""
    }
}
