package dev.wendercurent.tgws.turndiag;

import com.amurcanov.tgwsproxy.ui.CallInputDraft;
import org.junit.Test;

import static org.junit.Assert.*;

public class CallInputDraftTest {
    @Test
    public void sameEditorKeepsInputButAnotherProfileCannotInheritCredentials() {
        CallInputDraft store = new CallInputDraft();
        CallInputDraft.Inputs first = store.open("fields/expressturn/one", "First", "one.example", false);
        first.setUsername("fixture");
        first.setSecret("temporary");
        first.setName("New name");
        CallInputDraft.Inputs restored = store.open("fields/expressturn/one", "Original", "", false);
        assertSame(first, restored);
        assertEquals("New name", restored.getName());
        assertEquals("temporary", restored.getSecret());

        CallInputDraft.Inputs second = store.open("fields/expressturn/two", "Second", "two.example", false);
        assertNotSame(first, second);
        assertEquals("", first.getSecret());
        assertEquals("", second.getUsername());
        assertEquals("", second.getSecret());
        assertEquals("two.example", second.getServer());
    }

    @Test
    public void replacingOrDiscardingImportWipesRetainedBytesAndText() {
        CallInputDraft store = new CallInputDraft();
        CallInputDraft.Inputs draft = store.open("import/false/generic/", "First", "", false);
        byte[] first = {1, 2};
        byte[] second = {3, 4};
        draft.replaceFile(first);
        draft.replaceFile(second);
        assertArrayEquals(new byte[2], first);
        assertArrayEquals(new byte[] {3, 4}, draft.getFile());
        draft.setText("test");
        store.discard();
        assertArrayEquals(new byte[2], second);
        assertNull(draft.getFile());
        assertEquals("", draft.getText());
        assertNotSame(draft, store.open("import/false/generic/", "Next", "", false));
    }
}
