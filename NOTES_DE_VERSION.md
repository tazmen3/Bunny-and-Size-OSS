# Bunny and Size 0.7.0

Version stable pour **Windows 11 x64** et **Ubuntu x86_64**. Elle ajoute les NAS
Synology et Dropbox, la reprise d'une analyse annulée, et corrige les défauts
signalés dans la 0.6.0.

## Nouvelles sources : Synology et Dropbox

Les deux s'ouvrent depuis **Extensions** ou **Ajouter une source**. La lecture ne
modifie rien : seuls les noms et les tailles sont lus, jamais le contenu des
fichiers.

- **Synology (DSM)** : analyse un partage, ou tous les partages visibles du
  compte, sans les monter sur l'ordinateur. La connexion est chiffrée. Si le
  certificat du NAS n'est pas reconnu, son empreinte s'affiche et rien n'est
  envoyé avant votre confirmation.
- **Dropbox** : analyse tout le compte ou un dossier. Vous donnez votre accord
  dans le navigateur, puis collez le code affiché ; l'application ne voit jamais
  votre mot de passe. Sur un compte de 3 000 éléments, l'analyse a pris 3 secondes.
- **Hors ligne** : le dernier inventaire reste consultable sans connexion. Les
  dossiers non lus sont comptés, et les premiers sont nommés.
- **Connexion mémorisée** dans le coffre du système (Gestionnaire
  d'identification de Windows, KWallet ou trousseau sous Ubuntu) : sur demande
  pour Synology, toujours pour Dropbox. Elle s'efface depuis la même fenêtre.

## Analyse

- **Reprendre une analyse annulée** : le bouton **Reprendre** lit seulement les
  dossiers restants. Si la source a changé entre-temps, la reprise est refusée et
  le résultat partiel reste affiché.
- **Sous Ubuntu**, l'analyse en ligne de commande est bien plus rapide quand le
  système a beaucoup de montages, par exemple avec des paquets snap : 1,7 s au
  lieu de 33 s pour 197 000 éléments et 82 montages.
- **Réessayer** relance l'analyse quand un disque ou un partage est revenu.

## Affichage

- **Plusieurs écrans** : les fenêtres secondaires s'ouvrent sur l'écran de la
  fenêtre principale, et non plus toujours sur l'écran principal.
- **Dates en heure locale**, à la seconde, dans les tableaux, les mesures
  enregistrées et les rapports. Un rapport précise le décalage horaire.
- Une date ou un critère refusé vide le tableau : les anciens résultats ne
  restent plus affichés sous le message d'erreur.
- Un changement de langue s'applique aussi au message sur les résidus du dossier
  de travail et à celui qui suit un export de résultats.

## Doublons

- **Détails** nomme chaque dossier refusé, jusqu'à 32 erreurs par lecture.
- Les copies sont numérotées à partir de 1 dans chaque groupe.
- **Doublons parmi les résultats** indique « Complet, d'après les tailles
  enregistrées » quand tout a été lu, au lieu de « Couverture incomplète ».

## Exports et rapports

- **Rapports Excel** : tailles en octets et nombres de fichiers et de dossiers
  sont de vrais nombres, que l'on peut additionner.
- **Principaux postes** se termine par une ligne « Autres éléments » avec leur
  taille cumulée, au lieu de s'arrêter à huit sans le dire.
- **CSV** : les accents sont reconnus à l'ouverture dans un tableur.
- **Carte en SVG** : un nom trop long est abrégé par « … » ; le nom entier
  apparaît au survol.

## Ligne de commande

- Le refus d'un partage réseau nomme l'emplacement, la raison et quoi faire.
- Les apostrophes et les barres obliques inverses s'affichent normalement dans
  les messages.

## Si vous relisez les exports par un script

- Les CSV exportés depuis la fenêtre commencent par une marque UTF-8 (BOM).
- Dans le CSV et l'Excel des doublons, la colonne `representative` est remplacée
  par `copy`, le numéro de copie affiché à l'écran.
- Le format JSON Lines ne change pas. Les dates des exports de résultats restent
  en UTC.

## À savoir

- Les inventaires Synology et Dropbox se parcourent dossier par dossier, dans leur
  propre fenêtre. La carte, la recherche, les doublons et les rapports ne s'y
  appliquent pas encore.
- Sous Ubuntu, mémoriser une connexion demande `libsecret` (paquet
  `libsecret-1-0`) et un coffre déverrouillé. Dropbox ne se connecte pas sans
  coffre.
- **Oublier sur cet ordinateur** efface la connexion Dropbox de l'ordinateur,
  sans retirer l'accès. Pour le retirer, utilisez **Révoquer l'accès Dropbox**.
- Pour un compte Dropbox d'équipe, seul le dossier du membre est lu, pas l'espace
  d'équipe.
- Synology : les totaux dépendent des droits du compte. Une corbeille interdite
  rend le résultat « Partiel ». La double authentification est prévue mais n'a pas
  été essayée sur un vrai NAS.
- Une seule connexion Synology et une seule connexion Dropbox sont mémorisées.
- La reprise d'une analyse n'est possible que dans la même session, avant toute
  autre analyse. Les dossiers déjà lus ne sont pas relus : la vue indique les
  heures d'interruption et de reprise.
- Un disque retiré en pleine analyse donne un résultat « Partiel », sans dire que
  le disque a disparu. Une fois le disque revenu, cliquer sur **Analyser**.
- Sous Ubuntu, changer l'échelle d'un écran pendant que l'application est ouverte
  fausse la taille de sa fenêtre : relancer l'application.
- Les attributs Windows sont connus pour une analyse locale de la session. Une
  mesure enregistrée puis rouverte hors ligne peut ne pas les contenir.
- La planification se fait en ligne de commande, sans assistant dans la fenêtre.
- Les exécutables Windows ne sont pas signés, et Windows marque les fichiers
  téléchargés d'Internet : un avertissement SmartScreen est possible. Pour
  l'éviter, vérifiez l'empreinte SHA-256 du ZIP puis, avant de l'extraire, faites un
  clic droit dessus, **Propriétés**, cochez **Débloquer** et validez par **OK**.
  Laissez SmartScreen et votre antivirus activés.
- Sous Windows, l'application demande le
  [runtime Microsoft Visual C++ x64](https://aka.ms/vc14/vc_redist.x64.exe).
