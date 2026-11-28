package io.github.smilez115.janjinha;

import org.json.JSONException;
import org.json.JSONObject;

final class RoomNative {
    static {
        System.loadLibrary("janjinha_android");
    }

    private static native String exchange(String command);

    static JSONObject send(String action, Object... pairs) {
        JSONObject command = object(pairs);
        try {
            command.put("action", action);
            String response = exchange(command.toString());
            if (response == null) throw new IllegalStateException("Sinalização indisponível.");
            return new JSONObject(response);
        } catch (JSONException error) {
            throw new IllegalStateException("Resposta de sinalização inválida.", error);
        }
    }

    static JSONObject object(Object... pairs) {
        try {
            JSONObject object = new JSONObject();
            for (int index = 0; index < pairs.length; index += 2) {
                object.put((String) pairs[index], pairs[index + 1]);
            }
            return object;
        } catch (JSONException error) {
            throw new IllegalArgumentException("Mensagem de sinalização inválida.", error);
        }
    }
}
