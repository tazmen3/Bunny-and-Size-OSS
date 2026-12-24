# Bunny and Size 0.6.0

Version stable pour **Windows 11 x64** et **Ubuntu x86_64**. Elle rassemble
tout ce qui a été ajouté et corrigé depuis la 0.5.0.

## Recherche

- **Écran refait** : critères visibles d'un coup d'œil, par sections (nom et
  emplacement, taille, dates, propriétaire, attributs Windows). « Masquer les
  critères » laisse toute la place aux résultats.
- **Recherche multicritère** : jusqu'à huit conditions, reliées par « Toutes »
  ou « Au moins une », chacune inversable par « Sauf », et jusqu'à trois
  groupes. Une information non relevée est signalée : la recherche est alors
  marquée partielle, sans faux résultat.
- **Dates** : périodes toutes faites, calendrier ou date tapée. Les dates
  s'affichent en heure locale, à la minute.
- **Résultats en tableau** : un clic sur un en-tête trie toutes les
  correspondances, pas seulement la page affichée.
- **Recherches enregistrées** : enregistrer, appliquer, remplacer et supprimer
  des recherches nommées, que la ligne de commande sait aussi rejouer.
- **Chemins longs** et **éléments vides** se retrouvent en un clic.

## Comprendre l'espace utilisé

- **Répartition** par type de fichier, extension, ancienneté ou propriétaire,
  en camembert et en barres.
- **Évolution** : conservez deux mesures du même dossier et voyez quels
  dossiers expliquent la variation.
- **Carte** par niveaux avec relief 3D, colonnes au choix et triables, filtres
  par nom ou chemin qui recalculent les tailles et la carte.
- **Propriétaires** affichés par leur nom, sans réglage préalable.
- **Analyse partielle** : la cause et les dossiers non lus sont indiqués.

## Doublons

- Un fichier supprimé, verrouillé ou modifié pendant la comparaison n'écarte
  plus tout son groupe : lui seul est mis de côté et signalé.
- Moins de lectures sur les gros fichiers : ceux qui diffèrent au début ou à
  la fin ne sont plus lus en entier.
- Groupes numérotés, conservés après une annulation ; chaque erreur donne son
  dossier et sa raison.

## Exports et rapports

- Résultats de recherche et de doublons en CSV, JSON Lines ou classeur Excel.
- Rapports d'occupation, d'évolution et de comparaison en PDF, HTML ou Excel,
  ou imprimés. Le PDF et l'impression utilisent Edge, Chrome ou Chromium en
  local.
- Carte et Répartition en image SVG.

## Ligne de commande

- **Analyses planifiées** : `schedule run` enchaîne la mesure, les
  statistiques, l'export d'une recherche enregistrée et la comparaison avec
  l'exécution précédente. `schedule install` prépare une tâche du
  Planificateur Windows ou un minuteur systemd ; rien n'est créé sans
  `--apply`.
- `cache residues` repère les fichiers temporaires laissés par un arrêt brutal.

## Fiabilité

- Une erreur interne dans un traitement en arrière-plan ne ferme plus
  l'application, et une analyse peut être relancée.
- Une clé USB en FAT32 s'analyse aussi depuis sa racine (`E:\`) sous Windows.
  Elle était auparavant annoncée à tort comme refusée.
- L'application consomme moins de processeur au repos.
- Sur un volume presque plein, l'analyse démarre avec un budget réduit. Le
  dossier de travail se change sans redémarrer.
- **Mesures enregistrées** ne tombe plus en erreur au-delà de 128 analyses
  automatiques.

## À savoir

- Une analyse annulée repart du début ; la reprise est prévue pour la 0.7.
- Les attributs Windows sont connus pour une analyse locale de la session.
  Une mesure enregistrée puis rouverte hors ligne peut ne pas les contenir.
- À la taille de fenêtre par défaut, il faut faire défiler les critères pour
  voir toute la rangée de boutons de la recherche.
- La planification se fait en ligne de commande, sans assistant dans la
  fenêtre.
- Les exécutables Windows ne sont pas signés : un avertissement SmartScreen
  est possible. L'application demande le
  [runtime Microsoft Visual C++ x64](https://aka.ms/vc14/vc_redist.x64.exe).
- Après un changement de langue, le message sur les résidus du dossier de
  travail peut rester dans l'ancienne langue. Correction prévue pour la 0.7.
- Dans les doublons, **Détails** peut compter un dossier refusé sans le nommer.
  Correction prévue pour la 0.7.
- Si un disque devient inaccessible puis revient, **Réessayer** efface l'erreur
  sans relancer l'analyse : cliquer sur **Analyser**. Correction prévue pour
  la 0.7.
- Les partages réseau ont été retestés sous Windows seulement.
- Les connecteurs Synology et Dropbox prévus pour la 0.6 sont reportés à la
  0.7.
