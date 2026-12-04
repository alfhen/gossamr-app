import table from "../backend/providerKinds.json";
import { setProviderKinds } from "../lib/providerKinds";

// What the app sends at start, so tests of pure functions read the same table the page does.
setProviderKinds(table);
