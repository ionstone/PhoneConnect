package dev.ionstone.phoneconnect;

import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.content.Context;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.telecom.TelecomManager;
import android.telephony.SubscriptionInfo;
import android.telephony.SubscriptionManager;
import android.telephony.TelephonyManager;

import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.List;
import java.util.Locale;

/**
 * Shell-privileged call and audio-routing helpers invoked on demand by the Mac
 * app when Bluetooth HFP alone can't hang up or keeps defaulting audio to Mac.
 */
final class PhoneControl {
    /** BluetoothAdapter.ACTIVE_DEVICE_PHONE_CALL. */
    private static final int ACTIVE_DEVICE_PHONE_CALL = 1;
    /** AudioManager.MODE_COMMUNICATION_REDIRECT (API 33+). */
    private static final int MODE_COMMUNICATION_REDIRECT = 5;

    private PhoneControl() {
    }

    /** Accepts an incoming ringing call through Android TelecomManager. */
    static void answerCall() throws Exception {
        Context context = ShellRuntime.install();
        TelecomManager telecom = shellTelecomManager();
        TelephonyManager telephony = context.getSystemService(TelephonyManager.class);
        SubscriptionManager subscriptions = context.getSystemService(SubscriptionManager.class);
        int simState = readManagedTelephonyState(telephony, subscriptions);
        boolean managed = telecom != null && telecom.isInManagedCall();
        if (simState != TelephonyManager.CALL_STATE_RINGING && !managed) {
            System.out.println("idle");
            return;
        }
        telecom.acceptRingingCall();
        System.out.println("answered");
    }

    /** Ends any ringing or active call through Android TelecomManager. */
    static void endCall() throws Exception {
        Context context = ShellRuntime.install();
        TelecomManager telecom = shellTelecomManager();
        TelephonyManager telephony = context.getSystemService(TelephonyManager.class);
        SubscriptionManager subscriptions = context.getSystemService(SubscriptionManager.class);
        int simState = readManagedTelephonyState(telephony, subscriptions);
        boolean managed = telecom != null && telecom.isInManagedCall();
        if (simState == TelephonyManager.CALL_STATE_IDLE && !managed) {
            System.out.println("idle");
            return;
        }
        boolean ended = telecom != null && telecom.endCall();
        System.out.println(ended ? "ended" : "failed");
    }

    /** Prints current Telecom call state and active Bluetooth Headset devices. */
    static void callStatus() throws Exception {
        Context context = ShellRuntime.install();
        TelecomManager telecom = shellTelecomManager();
        System.out.println("in_call=" + telecom.isInCall());
        BluetoothAdapter adapter = shellBluetoothAdapter(context);
        List<BluetoothDevice> active = activeHeadsetDevices(adapter);
        if (active.isEmpty()) {
            System.out.println("active_headset=none");
        } else {
            for (BluetoothDevice device : active) {
                System.out.println("active_headset=" + device.getAddress() + " " + safeName(device));
            }
        }
        AudioManager audio = context.getSystemService(AudioManager.class);
        if (audio != null) {
            AudioDeviceInfo comm = audio.getCommunicationDevice();
            System.out.println("comm_device=" + (comm == null ? "none" : comm.getType()));
            System.out.println("mic_muted=" + audio.isMicrophoneMute());
        }
    }

    /**
     * Streams coarse Telephony/Telecom call state changes to stdout without
     * opening audio or muting the phone microphone, so the Mac never misses
     * incoming rings or call answers if Bluetooth HFP indicators lag or drop.
     */
    static void watchCalls() throws Exception {
        Context context = ShellRuntime.install();
        TelecomManager telecom = shellTelecomManager();
        TelephonyManager telephony = context.getSystemService(TelephonyManager.class);
        SubscriptionManager subscriptions = context.getSystemService(SubscriptionManager.class);
        AudioManager audio = context.getSystemService(AudioManager.class);
        Thread stdinWatch = new Thread(() -> {
            try {
                while (System.in.read() != -1) {
                }
            } catch (Exception ignored) {
            }
            System.exit(0);
        }, "watch-calls-stdin");
        stdinWatch.setDaemon(true);
        stdinWatch.start();
        System.out.println("READY");
        System.out.flush();
        String lastState = "idle";
        while (!Thread.currentThread().isInterrupted()) {
            String nextState = readCallState(telephony, telecom, subscriptions, audio);
            if (!nextState.equals(lastState)) {
                lastState = nextState;
                System.out.println("STATE " + nextState);
                System.out.flush();
            }
            Thread.sleep(80);
        }
    }

    private static int readManagedTelephonyState(TelephonyManager telephony, SubscriptionManager subscriptions) {
        if (telephony == null) {
            return TelephonyManager.CALL_STATE_IDLE;
        }
        int best = TelephonyManager.CALL_STATE_IDLE;
        if (subscriptions != null) {
            try {
                List<SubscriptionInfo> active = subscriptions.getActiveSubscriptionInfoList();
                if (active != null && !active.isEmpty()) {
                    for (SubscriptionInfo info : active) {
                        int subState = telephony.createForSubscriptionId(info.getSubscriptionId())
                                .getCallStateForSubscription();
                        if (subState == TelephonyManager.CALL_STATE_RINGING) {
                            return TelephonyManager.CALL_STATE_RINGING;
                        }
                        if (subState == TelephonyManager.CALL_STATE_OFFHOOK) {
                            best = TelephonyManager.CALL_STATE_OFFHOOK;
                        }
                    }
                    return best;
                }
            } catch (RuntimeException ignored) {
            }
        }
        try {
            return telephony.getCallStateForSubscription();
        } catch (RuntimeException ignored) {
            return TelephonyManager.CALL_STATE_IDLE;
        }
    }

    private static String readCallState(
            TelephonyManager telephony,
            TelecomManager telecom,
            SubscriptionManager subscriptions,
            AudioManager audio) {
        int simState = readManagedTelephonyState(telephony, subscriptions);
        if (simState == TelephonyManager.CALL_STATE_RINGING) {
            return "ringing";
        }
        if (simState == TelephonyManager.CALL_STATE_OFFHOOK) {
            return "offhook";
        }
        boolean managed = false;
        boolean inCall = false;
        if (telecom != null) {
            try {
                managed = telecom.isInManagedCall();
            } catch (RuntimeException ignored) {
            }
            try {
                inCall = telecom.isInCall();
            } catch (RuntimeException ignored) {
            }
        }
        if (managed) {
            if (telephony != null) {
                try {
                    int state = telephony.getCallState();
                    if (state == TelephonyManager.CALL_STATE_RINGING) {
                        return "ringing";
                    }
                    if (state == TelephonyManager.CALL_STATE_OFFHOOK) {
                        return "offhook";
                    }
                } catch (RuntimeException ignored) {
                }
            }
            return "dialing";
        }
        boolean voipAudio = false;
        if (audio != null) {
            try {
                int mode = audio.getMode();
                voipAudio = mode == AudioManager.MODE_IN_COMMUNICATION
                        || mode == AudioManager.MODE_RINGTONE
                        || mode == MODE_COMMUNICATION_REDIRECT;
            } catch (RuntimeException ignored) {
            }
        }
        boolean mergedTelecomState = false;
        if (telephony != null) {
            try {
                mergedTelecomState = telephony.getCallState() != TelephonyManager.CALL_STATE_IDLE;
            } catch (RuntimeException ignored) {
            }
        }
        if (inCall || voipAudio || mergedTelecomState) {
            return "voip";
        }
        return "idle";
    }

    /**
     * Clears Bluetooth as the active phone-call device when it points at the
     * Mac (or any Bluetooth headset if no filter address is provided), so
     * calls answered or dialed on the phone stay on the phone's earpiece.
     */
    static void routeToPhone(String macBluetoothAddress) throws Exception {
        Context context = ShellRuntime.install();
        BluetoothAdapter adapter = shellBluetoothAdapter(context);
        boolean clearedBt = false;
        if (adapter != null) {
            String target = normalizeBtAddress(macBluetoothAddress);
            List<BluetoothDevice> active = activeHeadsetDevices(adapter);
            boolean shouldClear = !active.isEmpty() && (target == null || matchesAny(active, target));
            if (shouldClear) {
                Method remove = BluetoothAdapter.class.getMethod("removeActiveDevice", int.class);
                Object result = remove.invoke(adapter, ACTIVE_DEVICE_PHONE_CALL);
                clearedBt = !Boolean.FALSE.equals(result);
            }
        }

        AudioManager audio = context.getSystemService(AudioManager.class);
        boolean clearedComm = false;
        if (audio != null) {
            AudioDeviceInfo current = audio.getCommunicationDevice();
            if (current != null && current.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO) {
                audio.clearCommunicationDevice();
                clearedComm = true;
            }
            if (audio.isBluetoothScoOn()) {
                audio.stopBluetoothSco();
                audio.setBluetoothScoOn(false);
                clearedComm = true;
            }
        }
        System.out.println("bt_cleared=" + clearedBt + " comm_cleared=" + clearedComm);
    }

    @SuppressWarnings({"unchecked", "deprecation"})
    private static BluetoothAdapter shellBluetoothAdapter(Context context) {
        try {
            BluetoothManager manager = context.getSystemService(BluetoothManager.class);
            if (manager != null && manager.getAdapter() != null) {
                return manager.getAdapter();
            }
            Class<?> sm = Class.forName("android.os.ServiceManager");
            Object binder = sm.getMethod("getService", String.class).invoke(null, "bluetooth_manager");
            if (binder != null) {
                Object ibm = Class.forName("android.bluetooth.IBluetoothManager$Stub")
                        .getMethod("asInterface", Class.forName("android.os.IBinder"))
                        .invoke(null, binder);
                Constructor<?> ctor = BluetoothAdapter.class.getDeclaredConstructor(
                        ibmClass(),
                        Context.class,
                        android.content.AttributionSource.class
                );
                ctor.setAccessible(true);
                return (BluetoothAdapter) ctor.newInstance(ibm, context, context.getAttributionSource());
            }
        } catch (Throwable ignored) {
        }
        return null;
    }

    private static Class<?> ibmClass() throws ClassNotFoundException {
        return Class.forName("android.bluetooth.IBluetoothManager");
    }

    @SuppressWarnings("unchecked")
    private static List<BluetoothDevice> activeHeadsetDevices(BluetoothAdapter adapter) {
        try {
            if (adapter == null) {
                return List.of();
            }
            Method getActive = BluetoothAdapter.class.getMethod("getActiveDevices", int.class);
            Object result = getActive.invoke(adapter, BluetoothProfile.HEADSET);
            if (result instanceof List<?>) {
                return (List<BluetoothDevice>) result;
            }
        } catch (Throwable ignored) {
        }
        return List.of();
    }

    private static boolean matchesAny(List<BluetoothDevice> devices, String target) {
        for (BluetoothDevice device : devices) {
            String addr = normalizeBtAddress(device.getAddress());
            if (target.equals(addr)) {
                return true;
            }
        }
        return false;
    }

    private static String normalizeBtAddress(String address) {
        if (address == null) {
            return null;
        }
        String trimmed = address.trim().toUpperCase(Locale.ROOT).replace('-', ':');
        return trimmed.isEmpty() ? null : trimmed;
    }

    private static TelecomManager shellTelecomManager() throws Exception {
        Context context = ShellRuntime.install();
        try {
            Constructor<TelecomManager> ctor = TelecomManager.class.getConstructor(Context.class);
            return ctor.newInstance(context);
        } catch (NoSuchMethodException ignored) {
            Method from = TelecomManager.class.getMethod("from", Context.class);
            return (TelecomManager) from.invoke(null, context);
        }
    }

    private static String safeName(BluetoothDevice device) {
        try {
            String name = device.getName();
            return name == null ? "" : name;
        } catch (SecurityException ignored) {
            return "";
        }
    }
}
