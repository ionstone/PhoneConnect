package dev.ionstone.phoneconnect;

import android.content.Context;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.telephony.TelephonyManager;

import java.io.IOException;
import java.lang.reflect.InvocationTargetException;
import java.util.ArrayDeque;
import java.util.Arrays;

/**
 * Serves call audio to the Mac over an abstract local socket, reached through
 * {@code adb forward} (USB, Wi-Fi, the phone's hotspot or a VPN alike).
 *
 * The Mac may connect before a call is live, for instance while the phone is
 * still ringing. A watcher follows the phone's audio mode and opens the
 * call's audio only while a call is in progress, telling the Mac with CALL
 * frames, so audio is ready the moment the call connects.
 */
final class AudioServer {
    /** The Mac connects right after READY; give up if it never does. */
    private static final long ACCEPT_TIMEOUT_MS = 20_000;
    private static final long MODE_POLL_MS = 100;
    /** AudioManager.MODE_CALL_SCREENING and MODE_CALL_REDIRECT (API 30 / 33). */
    private static final int MODE_CALL_SCREENING = 4;
    private static final int MODE_CALL_REDIRECT = 5;

    private static volatile boolean accepted;

    private AudioServer() {
    }

    static void serve(String socketName, int prebufferMs, boolean muteMic) throws Exception {
        LocalServerSocket server = new LocalServerSocket(socketName);
        exitUnlessConnectedWithin(ACCEPT_TIMEOUT_MS);
        System.out.println("READY " + Protocol.VERSION);
        System.out.flush();
        LocalSocket client = server.accept();
        accepted = true;
        server.close();

        Protocol.Channel channel = new Protocol.Channel(client.getInputStream(), client.getOutputStream());
        channel.sendText(Protocol.HELLO, "PhoneConnect " + Protocol.VERSION + " "
                + Protocol.SAMPLE_RATE + " " + Protocol.FRAME_MS);
        CallWatcher watcher = new CallWatcher(channel, prebufferMs, muteMic);
        try {
            watcher.start();
            receiveFromMac(channel, watcher);
        } finally {
            watcher.stop();
            client.close();
        }
    }

    /** Hands the Mac's microphone to the live call, until the Mac disconnects or quits. */
    private static void receiveFromMac(Protocol.Channel channel, CallWatcher watcher) throws IOException {
        while (true) {
            Protocol.Frame frame = channel.receive();
            if (frame == null || frame.type == Protocol.QUIT) {
                return;
            }
            if (frame.type == Protocol.UPLINK) {
                watcher.uplink(frame.payload);
            }
        }
    }

    private static void exitUnlessConnectedWithin(long timeoutMs) {
        Thread watchdog = new Thread(() -> {
            try {
                Thread.sleep(timeoutMs);
            } catch (InterruptedException ignored) {
                return;
            }
            if (!accepted) {
                System.out.println("ERROR the Mac didn't connect within " + timeoutMs / 1000 + " s");
                System.exit(2);
            }
        }, "accept-watchdog");
        watchdog.setDaemon(true);
        watchdog.start();
    }

    static String describe(Throwable error) {
        Throwable cause = error instanceof InvocationTargetException && error.getCause() != null
                ? error.getCause() : error;
        String message = cause.getMessage();
        return message == null ? cause.getClass().getSimpleName() : message;
    }

    static boolean isCallMode(int mode) {
        return mode == AudioManager.MODE_IN_CALL || mode == MODE_CALL_SCREENING || mode == MODE_CALL_REDIRECT;
    }

    static boolean isCallActive(AudioManager audio, TelephonyManager telephony) {
        int mode = audio.getMode();
        if (isCallMode(mode)) {
            return true;
        }
        // Samsung One UI switches Wi-Fi/VoLTE calls from MODE_IN_CALL to MODE_IN_COMMUNICATION;
        // check TelephonyManager so non-call apps using MODE_IN_COMMUNICATION don't trigger call audio.
        if (mode == AudioManager.MODE_IN_COMMUNICATION && telephony != null) {
            try {
                return telephony.getCallState() == TelephonyManager.CALL_STATE_OFFHOOK;
            } catch (RuntimeException ignored) {
                return false;
            }
        }
        return false;
    }

    /** Opens the call's audio when a call starts and closes it when it ends. */
    private static final class CallWatcher implements Runnable {
        private final Protocol.Channel channel;
        private final int prebufferMs;
        private final boolean muteMic;
        private volatile boolean running = true;
        private volatile LiveCall live;
        private Thread thread;

        CallWatcher(Protocol.Channel channel, int prebufferMs, boolean muteMic) {
            this.channel = channel;
            this.prebufferMs = prebufferMs;
            this.muteMic = muteMic;
        }

        void start() {
            thread = new Thread(this, "call-watcher");
            thread.start();
        }

        void uplink(byte[] pcm) {
            LiveCall current = live;
            if (current != null) {
                current.uplink(pcm);
            }
        }

        @Override
        public void run() {
            try {
                Context context = ShellRuntime.install();
                AudioManager audio = context.getSystemService(AudioManager.class);
                TelephonyManager telephony = context.getSystemService(TelephonyManager.class);
                while (running) {
                    boolean inCall = isCallActive(audio, telephony);
                    if (inCall && live == null) {
                        live = LiveCall.open(channel, prebufferMs, muteMic);
                        channel.sendText(Protocol.CALL, "1");
                    } else if (!inCall && live != null) {
                        closeLive();
                        channel.sendText(Protocol.CALL, "0");
                    }
                    Thread.sleep(MODE_POLL_MS);
                }
            } catch (InterruptedException stopping) {
                Thread.currentThread().interrupt();
            } catch (Exception error) {
                try {
                    channel.sendText(Protocol.ERROR, "watcher: " + describe(error));
                } catch (IOException macGone) {
                    System.out.println("ERROR watcher: " + describe(error));
                }
            } finally {
                closeLive();
            }
        }

        void stop() {
            running = false;
            if (thread != null) {
                thread.interrupt();
                try {
                    thread.join(2000);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            }
        }

        private void closeLive() {
            LiveCall current = live;
            live = null;
            if (current != null) {
                current.close();
            }
        }
    }

    /** One live call: the caller's voice out, the Mac's microphone in. */
    private static final class LiveCall {
        private final Downlink downlink;
        private final Uplink uplink;
        private final Boolean micWasMuted;
        private final boolean translationEnabled;

        private LiveCall(Protocol.Channel channel, int prebufferMs, Boolean micWasMuted, boolean translationEnabled) {
            this.downlink = new Downlink(channel);
            this.uplink = new Uplink(channel, prebufferMs);
            this.micWasMuted = micWasMuted;
            this.translationEnabled = translationEnabled;
        }

        static LiveCall open(Protocol.Channel channel, int prebufferMs, boolean muteMic) {
            Boolean micWasMuted = null;
            if (muteMic) {
                try {
                    micWasMuted = CallAudio.setPhoneMicMuted(true);
                } catch (Exception error) {
                    sendQuietly(channel, Protocol.ERROR, "mute: " + describe(error));
                }
            }
            boolean translationEnabled = CallAudio.setCallTranslationEnabled(true, muteMic);
            LiveCall call = new LiveCall(channel, prebufferMs, micWasMuted, translationEnabled);
            call.downlink.start();
            call.uplink.start();
            return call;
        }

        void uplink(byte[] pcm) {
            uplink.enqueue(pcm);
        }

        synchronized void close() {
            downlink.stop();
            uplink.stop();
            if (translationEnabled) {
                CallAudio.setCallTranslationEnabled(false, false);
            }
            if (micWasMuted != null) {
                try {
                    CallAudio.setPhoneMicMuted(micWasMuted);
                } catch (Exception error) {
                    System.out.println("ERROR restoring the phone microphone: " + describe(error));
                }
            }
        }
    }

    /**
     * Plays the Mac's microphone into the call on its own thread so blocking
     * AudioTrack.write calls never stall socket reads and build up TCP lag.
     */
    private static final class Uplink {
        private final ArrayDeque<byte[]> queue = new ArrayDeque<>();
        private final int prefillFrames;
        private final int maxQueueFrames;
        private AudioTrack track;
        private volatile boolean running;
        private Thread thread;

        Uplink(Protocol.Channel channel, int prebufferMs) {
            this.prefillFrames = Math.max(1, prebufferMs / Protocol.FRAME_MS);
            this.maxQueueFrames = Math.max(8, this.prefillFrames * 2);
            try {
                this.track = CallAudio.openUplink(Math.max(Protocol.FRAME_BYTES * 6,
                        this.prefillFrames * Protocol.FRAME_BYTES * 2));
            } catch (Exception error) {
                sendQuietly(channel, Protocol.ERROR, "uplink: " + describe(error));
            }
        }

        void start() {
            if (track == null) {
                return;
            }
            running = true;
            thread = new Thread(this::run, "phoneconnect-uplink");
            thread.start();
        }

        void enqueue(byte[] pcm) {
            if (track == null) {
                return;
            }
            int evenLength = pcm.length & ~1;
            if (evenLength == 0) {
                return;
            }
            byte[] frame = evenLength == pcm.length ? pcm : Arrays.copyOf(pcm, evenLength);
            synchronized (queue) {
                if (!running) {
                    return;
                }
                queue.addLast(frame);
                if (queue.size() > maxQueueFrames) {
                    // Drop oldest queued frames down to prefillFrames to cap end-to-end delay.
                    while (queue.size() > prefillFrames) {
                        queue.pollFirst();
                    }
                }
                queue.notifyAll();
            }
        }

        private void run() {
            boolean started = false;
            int writtenSinceStart = 0;
            try {
                while (running) {
                    byte[] frame;
                    synchronized (queue) {
                        while (running && (started ? queue.isEmpty() : queue.size() < prefillFrames)) {
                            queue.wait();
                        }
                        if (!running) {
                            break;
                        }
                        frame = queue.pollFirst();
                    }
                    // 16-bit samples are already even-aligned by enqueue().
                    int written = track.write(frame, 0, frame.length);
                    if (written < 0) {
                        break;
                    }
                    if (!started) {
                        writtenSinceStart++;
                        if (writtenSinceStart >= prefillFrames) {
                            track.play();
                            started = true;
                        }
                    }
                }
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            } finally {
                running = false;
                if (track != null) {
                    track.release();
                }
            }
        }

        void stop() {
            synchronized (queue) {
                running = false;
                queue.clear();
                queue.notifyAll();
            }
            AudioTrack current = track;
            if (current != null) {
                try {
                    current.pause();
                    current.flush();
                } catch (IllegalStateException ignored) {
                }
            }
            if (thread != null) {
                try {
                    thread.join(1000);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            } else if (current != null) {
                current.release();
            }
        }
    }

    private static void sendQuietly(Protocol.Channel channel, int type, String text) {
        try {
            channel.sendText(type, text);
        } catch (IOException macGone) {
            System.out.println("ERROR " + text);
        }
    }

    /** Captures the caller's voice and sends it to the Mac. */
    private static final class Downlink implements Runnable {
        private final Protocol.Channel channel;
        private volatile boolean running = true;
        private volatile AudioRecord record;
        private Thread thread;

        Downlink(Protocol.Channel channel) {
            this.channel = channel;
        }

        void start() {
            thread = new Thread(this, "downlink");
            thread.start();
        }

        @Override
        public void run() {
            try {
                record = CallAudio.openDownlink();
                record.startRecording();
                if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                    throw new IllegalStateException("capturing the call didn't start");
                }
                byte[] frame = new byte[Protocol.FRAME_BYTES];
                while (running) {
                    int read = record.read(frame, 0, frame.length);
                    if (read < 0) {
                        throw new IllegalStateException("capture stopped (" + read + ")");
                    }
                    if (read > 0) {
                        channel.send(Protocol.DOWNLINK, frame, read);
                    }
                }
            } catch (Exception error) {
                if (running) {
                    sendQuietly(channel, Protocol.ERROR, "downlink: " + describe(error));
                }
            } finally {
                AudioRecord current = record;
                if (current != null) {
                    current.release();
                }
            }
        }

        void stop() {
            running = false;
            AudioRecord current = record;
            if (current != null && current.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                current.stop();
            }
            if (thread != null) {
                try {
                    thread.join(1000);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            }
        }
    }
}
