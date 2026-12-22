package dev.ionstone.phoneconnect;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;

/**
 * The two halves of a cellular call's audio, as the shell user can reach them:
 * the downlink (what the caller says) through the VOICE_DOWNLINK capture
 * source, and the uplink (what the caller hears) through the call-assistant
 * usage flagged for call redirection, which is how
 * AudioManager#getCallUplinkInjectionAudioTrack builds its track for cellular
 * calls. The shell user holds CALL_AUDIO_INTERCEPTION on Android 13 and later.
 */
final class CallAudio {
    /** AudioAttributes.USAGE_CALL_ASSISTANT, a system usage outside the public SDK. */
    private static final int USAGE_CALL_ASSISTANT = 17;
    /** AudioAttributes.USAGE_VOICE_COMMUNICATION. */
    private static final int USAGE_VOICE_COMMUNICATION = AudioAttributes.USAGE_VOICE_COMMUNICATION;
    /** AudioManager.CALL_REDIRECT_PSTN (API 33+). */
    private static final int CALL_REDIRECT_PSTN = 1;

    private CallAudio() {
    }

    static AudioRecord openDownlink() throws Exception {
        AudioFormat format = new AudioFormat.Builder()
                .setSampleRate(Protocol.SAMPLE_RATE)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                .build();
        int minimum = AudioRecord.getMinBufferSize(Protocol.SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord record = new AudioRecord.Builder()
                .setContext(ShellRuntime.install())
                .setAudioSource(MediaRecorder.AudioSource.VOICE_DOWNLINK)
                .setAudioFormat(format)
                .setBufferSizeInBytes(Math.max(minimum, Protocol.FRAME_BYTES * 8))
                .build();
        if (record.getState() != AudioRecord.STATE_INITIALIZED) {
            record.release();
            throw new IllegalStateException("the call downlink can't be captured on this phone");
        }
        return record;
    }

    static AudioTrack openUplink(int bufferBytes) throws Exception {
        AudioFormat format = new AudioFormat.Builder()
                .setSampleRate(Protocol.SAMPLE_RATE)
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                .build();
        AudioTrack injected = trySamsungVoiceTxUplink(format, bufferBytes);
        if (injected == null) {
            injected = tryCallUplinkInjection(format);
        }
        if (injected != null) {
            return injected;
        }
        AudioAttributes.Builder attributes = new AudioAttributes.Builder()
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH);
        AudioAttributes.Builder.class.getMethod("setSystemUsage", int.class)
                .invoke(attributes, USAGE_CALL_ASSISTANT);
        AudioAttributes.Builder.class.getMethod("setForCallRedirection").invoke(attributes);
        AudioTrack track = buildUplinkTrack(attributes.build(), format, bufferBytes, true);
        if (track == null) {
            throw new IllegalStateException("audio can't be played into calls on this phone");
        }
        return track;
    }

    /**
     * Samsung One UI injects uplink audio onto incall_music_uplink
     * (AUDIO_OUTPUT_FLAG_INCALL_MUSIC / TELEPHONY_TX) via USAGE_VOICE_COMMUNICATION
     * tagged with "VOICE_TX". AOSP's getCallUplinkInjectionAudioTrack instead
     * opens voice_tx without INCALL_MUSIC, which Qualcomm PAL drops silently here.
     */
    private static AudioTrack trySamsungVoiceTxUplink(AudioFormat format, int bufferBytes) {
        try {
            AudioAttributes.Builder attributes = new AudioAttributes.Builder()
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .setUsage(USAGE_VOICE_COMMUNICATION);
            AudioAttributes.Builder.class.getMethod("semAddAudioTag", String.class)
                    .invoke(attributes, "VOICE_TX");
            return buildUplinkTrack(attributes.build(), format, bufferBytes, false);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static AudioTrack buildUplinkTrack(
            AudioAttributes attributes,
            AudioFormat format,
            int bufferBytes,
            boolean withCallRedirectionMode) throws Exception {
        int minimum = AudioTrack.getMinBufferSize(Protocol.SAMPLE_RATE,
                AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack.Builder builder = new AudioTrack.Builder()
                .setContext(ShellRuntime.install())
                .setAudioAttributes(attributes)
                .setAudioFormat(format)
                .setBufferSizeInBytes(Math.max(minimum, bufferBytes))
                .setTransferMode(AudioTrack.MODE_STREAM);
        if (withCallRedirectionMode) {
            try {
                AudioTrack.Builder.class.getMethod("setCallRedirectionMode", int.class)
                        .invoke(builder, CALL_REDIRECT_PSTN);
            } catch (NoSuchMethodException ignored) {
            }
        }
        AudioTrack track = builder.build();
        if (track.getState() != AudioTrack.STATE_INITIALIZED) {
            track.release();
            return null;
        }
        return track;
    }

    private static AudioTrack tryCallUplinkInjection(AudioFormat format) {
        try {
            AudioManager audioManager = ShellRuntime.install().getSystemService(AudioManager.class);
            AudioTrack track = (AudioTrack) AudioManager.class
                    .getMethod("getCallUplinkInjectionAudioTrack", AudioFormat.class)
                    .invoke(audioManager, format);
            if (track != null && track.getState() == AudioTrack.STATE_INITIALIZED) {
                return track;
            }
            if (track != null) {
                track.release();
            }
        } catch (Throwable ignored) {
            // Fall back to building the call-redirection AudioTrack directly.
        }
        return null;
    }

    /** Mutes or unmutes the phone's own microphone; returns the previous state. */
    static boolean setPhoneMicMuted(boolean muted) throws Exception {
        AudioManager audioManager = ShellRuntime.install().getSystemService(AudioManager.class);
        boolean previous = audioManager.isMicrophoneMute();
        audioManager.setMicrophoneMute(muted);
        return previous;
    }

    /**
     * On Samsung One UI, enables call-translation uplink injection
     * (l_call_translation_mode=on) so VOICE_TX reaches incall_music_uplink,
     * and sets l_voice_tx_control_mode to 1 only when suppressing the phone mic.
     * Signature: semSetCallTranslationEnabled(enabled, txControlMode, rxControlMode).
     */
    static boolean setCallTranslationEnabled(boolean enabled, boolean mutePhoneMic) {
        try {
            AudioManager audioManager = ShellRuntime.install().getSystemService(AudioManager.class);
            AudioManager.class
                    .getMethod("semSetCallTranslationEnabled", boolean.class, int.class, int.class)
                    .invoke(audioManager, enabled, enabled && mutePhoneMic ? 1 : 0, 0);
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }
}
