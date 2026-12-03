//! Fonts for the web page apps in RAST's windows (WordCraft and the other
//! Craft apps): every account's apps get them as the fonts installed on
//! "this computer".
//!
//! RAST keeps them in `<data_dir>/fonts` ([`dir`]) and fills the folder
//! itself ([`spawn`]): a set of fonts under the SIL Open Font License from
//! Google Fonts' repository at a fixed commit, each checked against its size
//! and SHA-256 ([`KNOWN`]). The set holds fonts that measure like Word's
//! (Tinos for Times New Roman, Arimo for Arial, Cousine for Courier New,
//! Carlito for Calibri, Caladea for Cambria: WordCraft draws a document's
//! Word fonts with them, line for line) and the fonts Google Docs offers.
//! An administrator may put more font files in the folder (TrueType,
//! OpenType, collections, WOFF, WOFF2), such as fonts they hold a licence
//! for: every account's apps get those too. A font of the set that leaves
//! the folder comes back when RAST starts.
//!
//! The window hands the fonts to the app's page as `window.queryLocalFonts`
//! answers them (see `apphost/web_bridge.js`), and WordCraft takes them with
//! its own Load System Installed Fonts (`font.loadSystem`), which the window
//! runs once a document is open. Nothing of them goes into the account's
//! storage: each start reads them from the browser's cache.

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, UNIX_EPOCH},
};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{config::Config, packages::net::OriginPolicy, storage::safe_path};

/// The folder in the data directory.
pub const FOLDER: &str = "fonts";
/// At most this many fonts are offered.
pub const MAX_FONTS: usize = 500;
/// A font file larger than this is left out.
pub const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;
/// The longest name table read.
const MAX_NAME_TABLE: u32 = 1024 * 1024;
/// Where the set comes from.
const SOURCE_HOST: &str = "raw.githubusercontent.com";
/// google/fonts at the commit the set is checked against.
const GOOGLE_FONTS: &str = "ea38d571f5afd617cab890d5e86377c75ced3e99";
/// google/fonts before Merriweather became one 4.6 MB variable font per
/// slant: its four static styles are a seventh of that.
const MERRIWEATHER_STATIC: &str = "e9263a54d43d89ddcf351c5ae8ab2179f1aebc89";
/// After a failed fetch, RAST tries again after this long (doubling, up to [`RETRY_MAX`]).
const RETRY_FIRST: Duration = Duration::from_secs(10 * 60);
const RETRY_MAX: Duration = Duration::from_secs(12 * 3600);

/// A font of the set: its file in google/fonts and what it must be.
pub struct Known {
    pub commit: &'static str,
    /// Its path in the repository.
    pub path: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

const fn known(commit: &'static str, path: &'static str, size: u64, sha256: &'static str) -> Known {
    Known {
        commit,
        path,
        size,
        sha256,
    }
}

/// The set RAST keeps (26.7 MiB): Word's measures, then Google Docs' fonts,
/// then a few more that documents often use.
pub const KNOWN: &[Known] = &[
    known(
        GOOGLE_FONTS,
        "ofl/tinos/Tinos-Regular.ttf",
        521588,
        "60a0e8ef0c04dd5dd69ffe91025fa2ae5836cbd35600a82ba031977557e2cb61",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/tinos/Tinos-Italic.ttf",
        565016,
        "5942266ed398b155d7dc23e36833e7ec6be988f2439bdbeb8ef1bede808eaa91",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/tinos/Tinos-Bold.ttf",
        597880,
        "393269dbab8899f938db19783eca5eac92eb431f7ae0ab45b8349ca895f1a06b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/tinos/Tinos-BoldItalic.ttf",
        578976,
        "a5de79f0fe863ea0954757acb3d47b3ccd0a930ce3dd5b97230cd3866790a06e",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/arimo/Arimo[wght].ttf",
        496268,
        "e43898b143ec826ac8cb4034816458a7047fbe0836558de2a1f8c6223ae3e0ca",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/arimo/Arimo-Italic[wght].ttf",
        543196,
        "a80fc54fd0233c1dfe298577c4d00f5ae81d5bb83510975e473c47e699b7f4ed",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/cousine/Cousine-Regular.ttf",
        296856,
        "1da22250675fc4c42fcf3a9736c44bc0570516105331443b663fd5cfbd1412fe",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/cousine/Cousine-Italic.ttf",
        306880,
        "ea2a76ae3d0ece9cd59f0d30fdc08dd70e8f5f457beee5b0852a7b50c2286c7c",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/cousine/Cousine-Bold.ttf",
        298048,
        "17c8a7245156d2253531c9e529474937b09d9f641c5ae7695c5e33f22822eef4",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/cousine/Cousine-BoldItalic.ttf",
        308292,
        "848e858726fee0ae27b754e4cd6a2755209bf1428a8c91f747696d58c33906c3",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/carlito/Carlito-Regular.ttf",
        628032,
        "f6418f708baede9789daef5d458c0f53d2a888af9820e8062934e504fedc6595",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/carlito/Carlito-Italic.ttf",
        615236,
        "0b019225e58d702bfedcbd35c21696769f8ee115cb6343f84c2f240312450d1c",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/carlito/Carlito-Bold.ttf",
        682468,
        "bb5d20f79b82599ec72983597437373a80f2d2085fa91fc144fd74e876a594db",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/carlito/Carlito-BoldItalic.ttf",
        808508,
        "b32928186c119599e03ca6a1ffc680fdcb7fac95772f4b95d989cf6cd3861517",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/caladea/Caladea-Regular.ttf",
        81600,
        "f1e899278b7b4491aba5b6a8253c4b04c050cc59b21865be5c37559a775153cd",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/caladea/Caladea-Italic.ttf",
        83780,
        "4359a8e24f748b6447b1ff6d7a174febe70961d29f8bb8634b56dacd740a3deb",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/caladea/Caladea-Bold.ttf",
        84492,
        "ae3cb2dcbc925809dd29d2a44e9802211cab66be541bacbfc9c08c74b27c3742",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/caladea/Caladea-BoldItalic.ttf",
        83356,
        "ccabaa7b7e2fdf253d2b1a5fa699dd8a3df8d835a9eb285ad82631a677eb76c0",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/gelasio/Gelasio[wght].ttf",
        168556,
        "4daecea457258c9ebeb8bc99ed3fd24353618bfad3ea4b93fa0b5d0468fc04e4",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/gelasio/Gelasio-Italic[wght].ttf",
        174212,
        "52559e845a4d33514e5f93bb9ae7dbeae1894a53f2c565a15f18af40cd337c09",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/amaticsc/AmaticSC-Regular.ttf",
        151624,
        "513a76f96d39a5366bd27c258674aaea35ee51c42b8f3060387f74649ee8c8aa",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/amaticsc/AmaticSC-Bold.ttf",
        156180,
        "d367beadee66efbb657d24d3d8f30f3b60633e9d5c8ded7385541cf775cabb4d",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/caveat/Caveat[wght].ttf",
        403648,
        "0bdb6b660482d31531b3945849fba5916b3ef8695da7024a9e6b9ee3c4157988",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/comfortaa/Comfortaa[wght].ttf",
        201756,
        "0fc3f45dc48b614db9c39181502544b37217ecbf8bee2fb35886992bc96c5bd3",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/comicneue/ComicNeue-Regular.ttf",
        57248,
        "a0ee5a37c8b27c4db0700137d928598b1e23b0089e1546a8961909176b779360",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/comicneue/ComicNeue-Italic.ttf",
        54392,
        "e06bfd1552f5c9464c5665733ffd69239b0593885dbb9e059688a5900f78cf98",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/comicneue/ComicNeue-Bold.ttf",
        55716,
        "3e7e5fccfd7e0788f317b43312151c1bd5cf058c9697a8d83eac3939050bd61e",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/comicneue/ComicNeue-BoldItalic.ttf",
        55928,
        "5c312c2a2fa64eee82f3b87fcfab8f3b12a5e59b043124401d322eb323cfbf16",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ebgaramond/EBGaramond[wght].ttf",
        851176,
        "ef9512f92f6d579e5dc75af59a5a4b1b8b47d2eda89e00b954d44520e5369027",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ebgaramond/EBGaramond-Italic[wght].ttf",
        754468,
        "bba2c4499c93c9612b90b9825d32b07da52fce2fe57562a1eb6b833553f93c4e",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lexend/Lexend[wght].ttf",
        175756,
        "3add53e641fbc81da64da4bb254285e2831b52b029527bc0714e2b9610832ee6",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lobster/Lobster-Regular.ttf",
        406076,
        "d6568e697fd50cedc0be04d8aae4127fe95add607e7bff954ca88604be80c205",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lora/Lora[wght].ttf",
        212196,
        "822a6621ccbe8d97d20ac88c1c41f5615c9c2c202eaa75f272cd452aac6475a7",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lora/Lora-Italic[wght].ttf",
        221232,
        "22d8d8854b53807aa664ca34f2031a9ed57a1d0dea296b8b96cdd3aad937a2b3",
    ),
    known(
        MERRIWEATHER_STATIC,
        "ofl/merriweather/Merriweather-Regular.ttf",
        156096,
        "bc38fe756b3e259248183fc0b75ad81b02774f3ca68e5e544e925827b0186d40",
    ),
    known(
        MERRIWEATHER_STATIC,
        "ofl/merriweather/Merriweather-Italic.ttf",
        149340,
        "fc80dbac0ca9da894ae1801df9abe58f6dcca179ec4f8f6f7ea80fd13a1d387d",
    ),
    known(
        MERRIWEATHER_STATIC,
        "ofl/merriweather/Merriweather-Bold.ttf",
        149112,
        "55139769a87085bff777f68e3ecf92450c21a04c5ddd1e9e9528960ba4088c9f",
    ),
    known(
        MERRIWEATHER_STATIC,
        "ofl/merriweather/Merriweather-BoldItalic.ttf",
        150560,
        "403b1bece3d70420e65c670315693e9bca255e9c95884d9cb2b334838e67b509",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/montserrat/Montserrat[wght].ttf",
        744936,
        "0f7b311b2f3279e4eef9b2f968bcdbab6e28f4daeb1f049f4f278a902bcd82f7",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/montserrat/Montserrat-Italic[wght].ttf",
        762376,
        "51607f316bc020e59f03cbf51543eecffbea501c0b31d73e5b82927c5cca442c",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/nunito/Nunito[wght].ttf",
        276932,
        "bb55a5ca5c2042335b3991af27c4d0705d0ef41cac6164ac737fd8f2a1e85207",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/nunito/Nunito-Italic[wght].ttf",
        281832,
        "b520cc871868b0acfca1beda875df7f4a44ebce914f8a89f83977fc9c09529c8",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/oswald/Oswald[wght].ttf",
        172088,
        "5b38c246e255a12f5712d640d56bcced0472466fc68983d2d0410ec0457c2817",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/pacifico/Pacifico-Regular.ttf",
        329380,
        "5b6c0d5334a7bf77dea52b975c5a0c408878c0f7115ed5b6fb151f634b7bf701",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/playfairdisplay/PlayfairDisplay[wght].ttf",
        300724,
        "c40f2293766a503bc70cce9e512ef844a4ccb7cbcde792fe2ea31d191917d8d6",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/playfairdisplay/PlayfairDisplay-Italic[wght].ttf",
        278688,
        "a5e26dc5e2e77fb2803a0bf02fd4f81ee136ec8dea863ccdb0c59a263b21378b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/roboto/Roboto[wdth,wght].ttf",
        488584,
        "d7598e12c5dbef095ff8272cfc55da0250bd07fbdecbac8a530b9b277872a134",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/roboto/Roboto-Italic[wdth,wght].ttf",
        530944,
        "9725a847af6b460ffca162ae66d20dad48b01876137947180b42d7dcd7887182",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/robotomono/RobotoMono[wght].ttf",
        183700,
        "66a80e79d17e4c7cabd162e2916578a4cc08fd19eef6e2a643305eae9c567b2b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/robotomono/RobotoMono-Italic[wght].ttf",
        196792,
        "49ac343bb7b070071e53f0a8a501d68d140ed98ebd0a43b6b8fb96cf22f09ff7",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/spectral/Spectral-Regular.ttf",
        261088,
        "c89021dc20720c8d0dcf40b0b2f6e00c13665fa8041717f581396f51b8c78f5d",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/spectral/Spectral-Italic.ttf",
        270468,
        "7ec97244259db4008c4b1224c7914e5371c797c0044af9d85c2d761ba0e5f787",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/spectral/Spectral-Bold.ttf",
        273220,
        "70ddb1ec6ae3b0b8d0c79231f670de786978f19baeba2130757526e407aebf9b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/spectral/Spectral-BoldItalic.ttf",
        284356,
        "709fa4f2da9be216fd52125db2d6caa4f90150f48de1a453c9ecf91117ab49b6",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/opensans/OpenSans[wdth,wght].ttf",
        532636,
        "36643644f318a812aab2d2ed3bb98f8cf0872527f835fe9398d95fe6b9adb878",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/opensans/OpenSans-Italic[wdth,wght].ttf",
        583992,
        "fe269381e992f32e135801740998544d6235061e37c93ec067ad2be3edd5b17b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lato/Lato-Regular.ttf",
        656568,
        "d636e4683231f931eda222d588e944d082bfd3bdba02f928bee461c0f185b251",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lato/Lato-Italic.ttf",
        722900,
        "e399c44efe1387100531d26c7e4800c5d12251b890d6654a3098c7c679cb1786",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lato/Lato-Bold.ttf",
        656544,
        "8a0aace75d33794eece4b28187bfc1df0bbd2888b5d8a56e01788c8d65d16be1",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/lato/Lato-BoldItalic.ttf",
        698364,
        "62c1b7f0d2e74b45960154c3520efc337b553db0961bfdc950d5618334596cc8",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/poppins/Poppins-Regular.ttf",
        160316,
        "7e65201e9b79159e2300267cc885e16c8dcef2424cdfa09a29bfb0980a94a7ba",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/poppins/Poppins-Italic.ttf",
        184544,
        "4fa76ae75b40f926420514044722cb97f32186cafd3b38263cc34dad7174d46d",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/poppins/Poppins-Bold.ttf",
        155996,
        "983676516167748b74de6f4771fb384c664fd913acb8b471122ecacf5da5ea6c",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/poppins/Poppins-BoldItalic.ttf",
        179108,
        "3572ac8116a0ac7317d342262b29937bcbaf94d8f03f90df6fe666fa7e2fb43a",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/raleway/Raleway[wght].ttf",
        312352,
        "8bbcc3eb8275c388f4bcd998832f8a4b943eadbaf6a595205312774b5951aefb",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/raleway/Raleway-Italic[wght].ttf",
        318476,
        "96629caf2202183fab46c70237055a7d67e6a5400b85413d45a77ed6f2a0770c",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/sourcecodepro/SourceCodePro[wght].ttf",
        212340,
        "b400fc584e10aff25d0e775ce181b4fc1c5ea1b5dc37b81aeb2084375b945790",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/sourcecodepro/SourceCodePro-Italic[wght].ttf",
        174852,
        "6db77d25aa7b30eff449305b5c998e475694c74d398421127ea5a60f536413cd",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/librebaskerville/LibreBaskerville[wght].ttf",
        171900,
        "05a95421961341c5b2556285e8415df9db27dab4f4abe22b446b3c6a8b916c5d",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/librebaskerville/LibreBaskerville-Italic[wght].ttf",
        167456,
        "223959683dc73ec4437bd61fabaa4b3f22209e22855ffd3aee36ba61a5116e97",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/crimsontext/CrimsonText-Regular.ttf",
        107200,
        "48e6c5d5ad1d01599d374ecb817e15890d1feb3b8a3a88e527d44c90389e1f06",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/crimsontext/CrimsonText-Italic.ttf",
        110216,
        "4ed1699ac7c64e8b3d33f6bb8323c3d7206b0d7bacb9ee2d65c697e6014d29de",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/crimsontext/CrimsonText-Bold.ttf",
        112796,
        "a3a0765fc5e8d0b49b540a23aefe0184887dd79f06a0bdf4db7035cea6befa93",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/crimsontext/CrimsonText-BoldItalic.ttf",
        115112,
        "467013e913e46304760461c46661c994b2aa1769e3fbd31371026300315181b4",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/courierprime/CourierPrime-Regular.ttf",
        71188,
        "72f793376f8e2841656bf21d77a5de010f2929bd6956a22ee848ad0c7eb978af",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/courierprime/CourierPrime-Italic.ttf",
        79980,
        "f1b9a5829789f7e56432a9f3bc7665ef4531dbba1c112639e48bef39621a006b",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/courierprime/CourierPrime-Bold.ttf",
        72856,
        "ff1f38786c849d1c41fa8e447960abdb2bd75fdfb0cfcdeb524fad65a5af3638",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/courierprime/CourierPrime-BoldItalic.ttf",
        80872,
        "3355273f3ea6d6362658f9564f4e83d59e156cf1a182e3c1592b5c5943627dcc",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/inconsolata/Inconsolata[wdth,wght].ttf",
        347180,
        "23ded25b447074d00659392bf9b1123d89df55cb07b0ad9bfef3366d199b5fcb",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptserif/PT_Serif-Web-Regular.ttf",
        359048,
        "a4951fade06ff8f09b7673aa81ffb65a8cd409e24d3289a6dc670bc4dda2557a",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptserif/PT_Serif-Web-Italic.ttf",
        375356,
        "f57e95ff9dc85691a3b2e193f2028db36f6663939a46c0fc4f286d618b80b7ce",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptserif/PT_Serif-Web-Bold.ttf",
        339996,
        "038ba7336bd7ea14f12ad155bed51a4345cac5153275d521dec3ba04021c526e",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptserif/PT_Serif-Web-BoldItalic.ttf",
        337580,
        "f003788ba08981eb0988b3557a6f224a53dab49c20e283e8b74d5af3c466f8be",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptsans/PT_Sans-Web-Regular.ttf",
        442960,
        "9cc831490532009bae2b3ce0d39c62adfc889060beb421593bfd9d2396d0f10a",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptsans/PT_Sans-Web-Italic.ttf",
        436452,
        "5a90fe2d0cd798700935240580bdcc12c0ffc9102c0c7163b3418e13bc21debd",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptsans/PT_Sans-Web-Bold.ttf",
        470240,
        "3128bd5ecf01816e59a23d54c57a7a6b14615b07db53ff277c77376010265b05",
    ),
    known(
        GOOGLE_FONTS,
        "ofl/ptsans/PT_Sans-Web-BoldItalic.ttf",
        375204,
        "81ac221cdd02bccfa679c74adb122478e9d092e65a722e31ca11469961483785",
    ),
];

impl Known {
    /// Its file's name in the folder (a variable font's axes, `[wght]`, left out).
    pub fn file_name(&self) -> String {
        let name = self.path.rsplit('/').next().unwrap_or(self.path);
        let mut out = String::with_capacity(name.len());
        let mut depth = 0usize;
        for c in name.chars() {
            match c {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                _ if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out
    }

    fn url(&self) -> String {
        let path: String = self
            .path
            .chars()
            .map(|c| match c {
                '[' => "%5B".to_string(),
                ']' => "%5D".to_string(),
                ',' => "%2C".to_string(),
                c => c.to_string(),
            })
            .collect();
        format!("https://{SOURCE_HOST}/google/fonts/{}/{path}", self.commit)
    }
}

/// The fonts folder.
pub fn dir(config: &Config) -> PathBuf {
    config.data_dir.join(FOLDER)
}

static GETTING: AtomicBool = AtomicBool::new(false);

/// Whether RAST is getting fonts of the set now.
pub fn getting() -> bool {
    GETTING.load(Ordering::Relaxed)
}

/// Fill the folder with the set (now, and again after a failure).
pub fn spawn(config: &Config) {
    let folder = dir(config);
    tokio::spawn(async move {
        let mut wait = RETRY_FIRST;
        loop {
            GETTING.store(true, Ordering::Relaxed);
            let into = folder.clone();
            let result = tokio::task::spawn_blocking(move || fetch_missing(&into))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            GETTING.store(false, Ordering::Relaxed);
            match result {
                Ok(0) => return,
                Ok(fetched) => {
                    tracing::info!(fetched, folder = %folder.display(), "fonts for the apps are in place");
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, retry_in_secs = wait.as_secs(), "getting fonts for the apps failed");
                }
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MAX);
        }
    });
}

/// Fetch the fonts of the set the folder lacks (or holds other bytes of);
/// how many it fetched.
pub fn fetch_missing(folder: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(folder)
        .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
    let policy = OriginPolicy::new([SOURCE_HOST]);
    let mut fetched = 0;
    let mut failed: Vec<String> = Vec::new();
    for font in KNOWN {
        let name = font.file_name();
        let target = folder.join(&name);
        if holds(&target, font) {
            continue;
        }
        let part = folder.join(format!(".{name}.part"));
        let got = crate::packages::net::download_verified(
            &font.url(),
            &policy,
            &part,
            font.size,
            font.sha256,
            &mut |_, _| {},
            &|| false,
        )
        .and_then(|()| {
            std::fs::rename(&part, &target).map_err(|e| format!("cannot keep {name}: {e}"))
        });
        match got {
            Ok(()) => fetched += 1,
            Err(error) => {
                let _ = std::fs::remove_file(&part);
                failed.push(format!("{name}: {error}"));
            }
        }
    }
    if failed.is_empty() {
        Ok(fetched)
    } else {
        Err(format!(
            "{} of {} fonts are missing ({})",
            failed.len(),
            KNOWN.len(),
            failed.into_iter().take(3).collect::<Vec<_>>().join("; ")
        ))
    }
}

/// Whether `path` is a file with the font's bytes.
fn holds(path: &Path, font: &Known) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == font.size => {}
        _ => return false,
    }
    let Ok(mut file) = safe_path::open_read_no_follow(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    if std::io::copy(&mut file, &mut hasher).is_err() {
        return false;
    }
    hex::encode(hasher.finalize()) == font.sha256
}

/// A font the apps get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Font {
    /// Its file's name in the folder.
    pub file: String,
    pub family: String,
    pub style: String,
    pub full_name: String,
    pub postscript_name: String,
    pub size: u64,
    /// Changes when the file does (the browser keeps one version).
    pub version: String,
}

/// A font file's media type, from its first bytes (None: not a font).
pub fn media_type(first: &[u8]) -> Option<&'static str> {
    match first.get(..4)? {
        [0, 1, 0, 0] | b"true" => Some("font/ttf"),
        b"OTTO" => Some("font/otf"),
        b"ttcf" => Some("font/collection"),
        b"wOFF" => Some("font/woff"),
        b"wOF2" => Some("font/woff2"),
        _ => None,
    }
}

/// Whether `name` may be a font file's name in the folder.
pub fn valid_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
        && [".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2"]
            .iter()
            .any(|ext| lower.ends_with(ext))
}

/// The font file `name` in `folder`: its path, metadata and media type.
pub fn find(folder: &Path, name: &str) -> Option<(PathBuf, std::fs::Metadata, &'static str)> {
    if !valid_name(name) {
        return None;
    }
    let path = folder.join(name);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    let mut first = [0u8; 4];
    let mut file = safe_path::open_read_no_follow(&path).ok()?;
    file.read_exact(&mut first).ok()?;
    let kind = media_type(&first)?;
    Some((path, meta, kind))
}

/// A file's version: its length and when it changed.
pub fn version_of(meta: &std::fs::Metadata) -> String {
    let changed = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{changed:x}", meta.len())
}

#[derive(Debug, Clone, Default)]
struct Names {
    family: Option<String>,
    style: Option<String>,
    full: Option<String>,
    postscript: Option<String>,
}

type NameCache = HashMap<PathBuf, (String, Names)>;
static NAMES: Mutex<Option<NameCache>> = Mutex::new(None);

/// The fonts in `folder`, by family and style.
pub fn list(folder: &Path) -> Vec<Font> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut fonts = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        if fonts.len() >= MAX_FONTS {
            break;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((path, meta, _)) = find(folder, &name) else {
            continue;
        };
        let version = version_of(&meta);
        let names = cached_names(&path, &version);
        seen.push(path);
        let stem = name
            .rsplit_once('.')
            .map_or(name.as_str(), |(stem, _)| stem)
            .to_string();
        let family = names.family.unwrap_or_else(|| stem.clone());
        let style = names.style.unwrap_or_else(|| "Regular".into());
        let full_name = names.full.unwrap_or_else(|| format!("{family} {style}"));
        let postscript_name = names.postscript.unwrap_or_else(|| {
            stem.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect()
        });
        fonts.push(Font {
            file: name,
            family,
            style,
            full_name,
            postscript_name,
            size: meta.len(),
            version,
        });
    }
    // Forget the files that left.
    if let Ok(mut cache) = NAMES.lock() {
        if let Some(cache) = cache.as_mut() {
            cache.retain(|path, _| !path.starts_with(folder) || seen.contains(path));
        }
    }
    fonts.sort_by(|a, b| {
        (a.family.to_lowercase(), a.style.to_lowercase(), &a.file).cmp(&(
            b.family.to_lowercase(),
            b.style.to_lowercase(),
            &b.file,
        ))
    });
    fonts
}

fn cached_names(path: &Path, version: &str) -> Names {
    if let Ok(cache) = NAMES.lock() {
        if let Some((kept, names)) = cache.as_ref().and_then(|c| c.get(path)) {
            if kept == version {
                return names.clone();
            }
        }
    }
    let names = read_names(path).unwrap_or_default();
    if let Ok(mut cache) = NAMES.lock() {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(path.to_path_buf(), (version.to_string(), names.clone()));
    }
    names
}

/// A TrueType or OpenType font's names (a collection's first font's); None
/// for WOFF and WOFF2, whose tables are compressed.
fn read_names(path: &Path) -> Option<Names> {
    let mut file = safe_path::open_read_no_follow(path).ok()?;
    let mut head = [0u8; 16];
    file.read_exact(&mut head[..12]).ok()?;
    let start = if &head[..4] == b"ttcf" {
        let mut first = [0u8; 4];
        file.read_exact(&mut first).ok()?;
        u64::from(u32::from_be_bytes(first))
    } else if matches!(&head[..4], [0, 1, 0, 0] | b"OTTO" | b"true") {
        0
    } else {
        return None;
    };
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut offsets = [0u8; 12];
    file.read_exact(&mut offsets).ok()?;
    let tables = usize::from(u16::from_be_bytes([offsets[4], offsets[5]])).min(512);
    let mut directory = vec![0u8; tables * 16];
    file.read_exact(&mut directory).ok()?;
    let (offset, length) = directory.as_chunks::<16>().0.iter().find_map(|record| {
        (&record[..4] == b"name").then(|| {
            (
                u32::from_be_bytes([record[8], record[9], record[10], record[11]]),
                u32::from_be_bytes([record[12], record[13], record[14], record[15]]),
            )
        })
    })?;
    if length > MAX_NAME_TABLE {
        return None;
    }
    file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
    let mut table = vec![0u8; length as usize];
    file.read_exact(&mut table).ok()?;
    Some(parse_names(&table))
}

/// The names in a `name` table: Windows English names first, then any
/// Windows name, then Macintosh Roman ones.
fn parse_names(table: &[u8]) -> Names {
    let u16_at = |at: usize| {
        table
            .get(at..at + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    let (Some(count), Some(strings)) = (u16_at(2), u16_at(4)) else {
        return Names::default();
    };
    // (rank, text) for each name id: a lower rank wins.
    let mut found: HashMap<u16, (u8, String)> = HashMap::new();
    for i in 0..usize::from(count) {
        let at = 6 + i * 12;
        let (Some(platform), Some(encoding), Some(language), Some(id), Some(length), Some(offset)) = (
            u16_at(at),
            u16_at(at + 2),
            u16_at(at + 4),
            u16_at(at + 6),
            u16_at(at + 8),
            u16_at(at + 10),
        ) else {
            break;
        };
        if !matches!(id, 1 | 2 | 4 | 6 | 16 | 17) {
            continue;
        }
        let begin = usize::from(strings) + usize::from(offset);
        let Some(bytes) = table.get(begin..begin + usize::from(length)) else {
            continue;
        };
        let (rank, text) = match (platform, encoding) {
            (3, 0 | 1 | 10) => {
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| u16::from_be_bytes(*b))
                    .collect();
                (
                    if language == 0x0409 { 0 } else { 1 },
                    String::from_utf16_lossy(&units),
                )
            }
            (1, 0) => (
                2,
                bytes
                    .iter()
                    .map(|&b| if b.is_ascii() { b as char } else { '?' })
                    .collect(),
            ),
            _ => continue,
        };
        let text: String = text
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string();
        if text.is_empty() || text.len() > 200 {
            continue;
        }
        match found.get(&id) {
            Some((kept, _)) if *kept <= rank => {}
            _ => {
                found.insert(id, (rank, text));
            }
        }
    }
    let mut take = |id: u16| found.remove(&id).map(|(_, text)| text);
    let typographic_family = take(16);
    let typographic_style = take(17);
    Names {
        family: typographic_family.or_else(|| take(1)),
        style: typographic_style.or_else(|| take(2)),
        full: take(4),
        postscript: take(6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TrueType font file with only a `name` table holding `names` (id, text) as Windows English names.
    fn font_with_names(names: &[(u16, &str)]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut records = Vec::new();
        for (id, text) in names {
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for v in [
                3u16,
                1,
                0x0409,
                *id,
                bytes.len() as u16,
                strings.len() as u16,
            ] {
                records.extend(v.to_be_bytes());
            }
            strings.extend(bytes);
        }
        let mut table = Vec::new();
        for v in [0u16, names.len() as u16, (6 + records.len()) as u16] {
            table.extend(v.to_be_bytes());
        }
        table.extend(records);
        table.extend(strings);
        let mut file = vec![0, 1, 0, 0, 0, 1, 0, 16, 0, 0, 0, 0];
        file.extend(b"name");
        file.extend(0u32.to_be_bytes());
        file.extend(28u32.to_be_bytes());
        file.extend((table.len() as u32).to_be_bytes());
        file.extend(table);
        file
    }

    #[test]
    fn the_set_is_well_formed() {
        let mut names: Vec<String> = KNOWN.iter().map(Known::file_name).collect();
        assert!(names.iter().all(|name| valid_name(name)), "{names:?}");
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "each font has a file of its own");
        assert!(KNOWN.iter().all(|f| f.sha256.len() == 64 && f.size > 0));
        let total: u64 = KNOWN.iter().map(|f| f.size).sum();
        assert!(total < 32 * 1024 * 1024, "the set stays small: {total}");
        assert_eq!(KNOWN[0].file_name(), "Tinos-Regular.ttf");
        let arimo = KNOWN
            .iter()
            .find(|f| f.path.ends_with("Arimo[wght].ttf"))
            .unwrap();
        assert_eq!(arimo.file_name(), "Arimo.ttf");
        assert_eq!(
            arimo.url(),
            format!("https://raw.githubusercontent.com/google/fonts/{GOOGLE_FONTS}/ofl/arimo/Arimo%5Bwght%5D.ttf")
        );
        // Word's fonts have their measures in the set.
        for family in ["tinos", "arimo", "cousine", "carlito", "caladea"] {
            assert!(
                KNOWN
                    .iter()
                    .any(|f| f.path.starts_with(&format!("ofl/{family}/"))),
                "{family}"
            );
        }
    }

    #[test]
    fn names_come_from_the_font() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = font_with_names(&[
            (1, "Tinos"),
            (2, "Bold"),
            (4, "Tinos Bold"),
            (6, "Tinos-Bold"),
        ]);
        std::fs::write(dir.path().join("Tinos-Bold.ttf"), &bytes).unwrap();
        // A variable font's typographic names come first.
        let variable = font_with_names(&[
            (1, "Arimo Medium"),
            (2, "Regular"),
            (16, "Arimo"),
            (17, "Medium"),
            (6, "Arimo-Medium"),
        ]);
        std::fs::write(dir.path().join("Arimo.ttf"), &variable).unwrap();
        // Not fonts, or not offered: left out.
        std::fs::write(dir.path().join("notes.ttf"), b"hello, world").unwrap();
        std::fs::write(dir.path().join("readme.txt"), &bytes).unwrap();
        std::fs::write(dir.path().join(".Tinos.ttf.part"), &bytes).unwrap();
        std::fs::write(dir.path().join("empty.otf"), b"").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            dir.path().join("Tinos-Bold.ttf"),
            dir.path().join("Link.ttf"),
        )
        .unwrap();
        // A WOFF2 file is offered under its file's name.
        std::fs::write(dir.path().join("My Font.woff2"), b"wOF2 and the rest").unwrap();

        let fonts = list(dir.path());
        let summary: Vec<(String, String, String, String)> = fonts
            .iter()
            .map(|f| {
                (
                    f.file.clone(),
                    f.family.clone(),
                    f.style.clone(),
                    f.postscript_name.clone(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "Arimo.ttf".into(),
                    "Arimo".into(),
                    "Medium".into(),
                    "Arimo-Medium".into()
                ),
                (
                    "My Font.woff2".into(),
                    "My Font".into(),
                    "Regular".into(),
                    "MyFont".into()
                ),
                (
                    "Tinos-Bold.ttf".into(),
                    "Tinos".into(),
                    "Bold".into(),
                    "Tinos-Bold".into()
                ),
            ]
        );
        assert_eq!(fonts[2].full_name, "Tinos Bold");
        assert_eq!(fonts[2].size, bytes.len() as u64);

        let (_, _, kind) = find(dir.path(), "Tinos-Bold.ttf").unwrap();
        assert_eq!(kind, "font/ttf");
        assert!(find(dir.path(), "Link.ttf").is_none(), "links are left out");
        assert!(find(dir.path(), "../Tinos-Bold.ttf").is_none());
        assert!(find(dir.path(), "notes.ttf").is_none());
    }

    #[test]
    fn a_font_of_the_set_is_kept_only_with_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"\0\x01\0\0 a font".to_vec();
        let font = Known {
            commit: GOOGLE_FONTS,
            path: "ofl/x/X-Regular.ttf",
            size: bytes.len() as u64,
            sha256: Box::leak(hex::encode(Sha256::digest(&bytes)).into_boxed_str()),
        };
        let path = dir.path().join(font.file_name());
        assert!(!holds(&path, &font));
        std::fs::write(&path, &bytes).unwrap();
        assert!(holds(&path, &font));
        std::fs::write(&path, b"\0\x01\0\0 other!").unwrap();
        assert!(!holds(&path, &font), "same size, other bytes");
    }

    #[test]
    fn names_of_odd_tables_are_safe() {
        assert!(parse_names(&[]).family.is_none());
        assert!(parse_names(&[0, 0, 0, 200, 0, 6]).family.is_none());
        let mut table = vec![0, 0, 0, 1, 0, 18];
        for v in [3u16, 1, 0x0409, 1, 400, 0] {
            table.extend(v.to_be_bytes());
        }
        assert!(
            parse_names(&table).family.is_none(),
            "a name past the table's end"
        );
        assert_eq!(media_type(b"OTTO...."), Some("font/otf"));
        assert_eq!(media_type(b"%PDF"), None);
        assert!(valid_name("Tinos-Regular.ttf"));
        assert!(valid_name("Aptos Display.TTF"));
        assert!(!valid_name(".hidden.ttf"));
        assert!(!valid_name("a/b.ttf"));
        assert!(!valid_name("font.exe"));
    }
}
