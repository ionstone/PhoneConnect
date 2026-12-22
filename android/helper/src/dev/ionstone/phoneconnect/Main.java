package dev.ionstone.phoneconnect;

/**
 * PhoneConnect's phone-side helper. The Mac app pushes it over adb and runs it
 * as the shell user with app_process, the way scrcpy runs its server, so
 * nothing is installed on the phone:
 *
 * <pre>
 * app_process / dev.ionstone.phoneconnect.Main serve SOCKET PREBUFFER_MS [mute-mic]
 * app_process / dev.ionstone.phoneconnect.Main info
 * app_process / dev.ionstone.phoneconnect.Main tone [seconds]
 * app_process / dev.ionstone.phoneconnect.Main messages
 * app_process / dev.ionstone.phoneconnect.Main watch-messages
 * app_process / dev.ionstone.phoneconnect.Main send-sms  (JSON request on stdin)
 * app_process / dev.ionstone.phoneconnect.Main contacts
 * </pre>
 */
public final class Main {
    private Main() {
    }

    public static void main(String[] args) {
        int status = 0;
        try {
            run(args);
        } catch (Throwable error) {
            System.out.println("ERROR " + error);
            error.printStackTrace(System.out);
            status = 1;
        }
        // Binder and audio threads would otherwise keep app_process alive.
        System.exit(status);
    }

    private static void run(String[] args) throws Exception {
        String command = args.length > 0 ? args[0] : "";
        if (command.equals("contacts")) {
            PhoneContacts.print();
            return;
        }
        if (command.equals("messages")) {
            PhoneMessages.print();
            return;
        }
        if (command.equals("watch-messages")) {
            PhoneMessages.watch();
            return;
        }
        if (command.equals("send-sms")) {
            PhoneMessages.send();
            return;
        }
        ShellRuntime.install();
        switch (command) {
            case "serve":
                if (args.length < 3) {
                    throw new IllegalArgumentException("usage: serve SOCKET PREBUFFER_MS [mute-mic]");
                }
                boolean muteMic = args.length > 3 && args[3].equals("mute-mic");
                AudioServer.serve(args[1], Integer.parseInt(args[2]), muteMic);
                break;
            case "info":
                Diagnostics.info();
                break;
            case "tone":
                Diagnostics.tone(args.length > 1 ? Integer.parseInt(args[1]) : 8);
                break;
            case "answer-call":
                PhoneControl.answerCall();
                break;
            case "end-call":
                PhoneControl.endCall();
                break;
            case "status":
                PhoneControl.callStatus();
                break;
            case "route-phone":
                PhoneControl.routeToPhone(args.length > 1 ? args[1] : null);
                break;
            case "watch-calls":
                PhoneControl.watchCalls();
                break;
            default:
                throw new IllegalArgumentException(
                        "usage: serve | info | tone | answer-call | end-call | status | route-phone [mac] | watch-calls | contacts | messages | watch-messages | send-sms");
        }
    }
}
