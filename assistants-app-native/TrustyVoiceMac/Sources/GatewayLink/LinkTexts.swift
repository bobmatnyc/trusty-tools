import ConversationTester
import Foundation

// The rules of a failure are those of the iPhone app. Only sentences about its buttons, Face ID or Settings differ here.

extension SpokenTurnRefusal {
    /// Why the question had no answer. Test: `aFailedCheckIsNamed`
    init(_ error: any Error) {
        self = switch error {
        case LinkError.unpaired: .notPaired
        case LinkError.expired: .sessionEnded
        // `ChatError`: the key of the session cannot sign.
        case is LinkError, is ChatError: .notConnected
        case is URLError: .unreachable
        default: .unusableAnswer
        }
    }
}

extension LinkProblem {
    /// Test: `eachProblemSaysWhatBecameOfTheTurn`, `noTextRepeatsNotSent`
    init(_ error: LinkError) {
        let text: String? = switch error {
        case .notAPairingCode: "This is not a pairing link. Open Paired Devices in Trusty Assistants, make a new link and paste all of it. It starts with trustypair://."
        case .codeRefused: "The pairing link was not accepted. It works for 5 minutes and for one device. Make a new one in Paired Devices in Trusty Assistants."
        case .approvalTimedOut: "Trusty Voice was not approved in Paired Devices in time. Unlock to wait again, or remove the pairing."
        case .revoked: "Trusty Assistants no longer accepts Trusty Voice. Remove the pairing, then pair again with a new link."
        case .unreachable: "The gateway of Trusty Assistants cannot be reached. Check the network and Tailscale, then unlock again."
        case .unlockCancelled: "Touch ID was cancelled. Nothing was connected."
        case .noBiometrics: PairingText.noTouchID
        case .keyUnusable: "The key of Trusty Voice cannot be used. If the fingerprints of this Mac were changed, remove the pairing and pair again."
        case .storage: "The pairing cannot be read, saved or removed in the Keychain now. Try again."
        case .locked: "Trusty Voice is not connected to your assistant. Unlock first."
        case .expired: "The session with your assistant has ended. Unlock to start a new one."
        case .connecting: "Trusty Voice is not connected yet. Finish that first."
        case .unpaired: "Trusty Voice is not paired with Trusty Assistants."
        case .approval: "Trusty Voice does not approve or decline actions. Do that in Trusty Assistants. To answer a question, say a full sentence."
        case .notSent(let reason): reason
        default: nil
        }
        self.init(text ?? error.localizedDescription,
                  turn: error == .notConfirmed ? .notConfirmed : error.wasSent ? .sent : .notSent,
                  endsListening: error.endsListening)
    }

    /// Why Marin made no sound. The turn itself is not concerned.
    init(_ problem: MarinProblem) {
        let isOver = problem == .sessionEnded || problem == .notConnected
        let text: String = switch problem {
        case .sessionEnded: "The session with your assistant has ended."
        case .notConnected: "Trusty Voice is not connected to your assistant."
        default: problem.localizedDescription
        }
        self.init(text, turn: .sent, endsListening: isOver)
    }
}
